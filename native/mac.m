#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>
#import <Carbon/Carbon.h>
#import <Security/Security.h>
#include <stdatomic.h>
#include <dlfcn.h>

extern bool hop_event(unsigned kind, unsigned code, int x, int y, double px, double py, uint64_t flags);
extern void hop_tick(bool available);
extern bool hop_take_return_position(double *x, double *y);
extern void hop_return_position_applied(double x, double y);
extern bool hop_wants_cursor_capture(void);
extern void hop_cursor_capture(bool captured);
extern void hop_action(unsigned action, const char *value);
static CFMachPortRef tap;
static CFRunLoopSourceRef tapSource;
static atomic_uint unavailable;
static NSStatusItem *statusItem;
static NSMenuItem *statusLine;
static NSMenuItem *detailLine;
static bool cursorHidden;
static bool permitsBackgroundCursor;
static id menuOwner;
static atomic_int captureStage;

typedef int (*CursorConnection)(void);
typedef CGError (*CursorProperty)(int, int, CFStringRef, CFTypeRef);

// Quartz cursor visibility is normally foreground-only. Set the option on this
// process's WindowServer connection and fail locally if the OS omits the API.
static bool setBackgroundCursor(bool enabled) {
    CursorConnection connection = (CursorConnection)dlsym(RTLD_DEFAULT, "_CGSDefaultConnection");
    CursorProperty setProperty = (CursorProperty)dlsym(RTLD_DEFAULT, "CGSSetConnectionProperty");
    if (!connection || !setProperty) return false;
    int ownConnection = connection();
    return setProperty(ownConnection, ownConnection, CFSTR("SetsCursorInBackground"),
        enabled ? kCFBooleanTrue : kCFBooleanFalse) == kCGErrorSuccess;
}

int mac_capture_stage(void) { return atomic_load(&captureStage); }
void mac_begin_cursor_capture(void) { atomic_store(&captureStage, 0); }

static bool cursor(bool hidden) {
    if (hidden == cursorHidden) return cursorHidden;
    if (hidden) {
        if (!setBackgroundCursor(true)) {
            atomic_store(&captureStage, 1);
            return false;
        }
        permitsBackgroundCursor = true;
        if (CGDisplayHideCursor(kCGDirectMainDisplay) != kCGErrorSuccess) {
            setBackgroundCursor(false);
            permitsBackgroundCursor = false;
            atomic_store(&captureStage, 3);
            return false;
        }

        // Keep event deltas independent of the hidden Mac cursor without warping it.
        if (CGAssociateMouseAndMouseCursorPosition(false) != kCGErrorSuccess) {
            CGDisplayShowCursor(kCGDirectMainDisplay);
            setBackgroundCursor(false);
            permitsBackgroundCursor = false;
            atomic_store(&captureStage, 2);
            return false;
        }
        atomic_store(&captureStage, 4);
    } else {
        // Move the cursor before reconnecting hardware movement. Warping an
        // already connected cursor can briefly suppress that movement.
        double x, y;
        bool placed = false;
        if (hop_take_return_position(&x, &y)) {
            // This legacy setting controls the warp itself. Event-source
            // settings apply to posted events instead.
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
            CGError suppression = CGSetLocalEventsSuppressionInterval(0);
            placed = CGWarpMouseCursorPosition(CGPointMake(x, y)) == kCGErrorSuccess;
            CGSetLocalEventsSuppressionInterval(0.25);
#pragma clang diagnostic pop
            if (suppression != kCGErrorSuccess) {
                NSLog(@"Input Hop could not disable cursor warp suppression: %d", suppression);
            }
        }
        if (CGAssociateMouseAndMouseCursorPosition(true) != kCGErrorSuccess) {
            NSLog(@"Input Hop could not reconnect the Mac pointer. Retrying.");
            return false;
        }
        CGDisplayShowCursor(kCGDirectMainDisplay);
        if (placed) hop_return_position_applied(x, y);
        if (permitsBackgroundCursor) setBackgroundCursor(false);
        permitsBackgroundCursor = false;
    }
    cursorHidden = hidden;
    return cursorHidden;
}

static bool available(void) {
    return !unavailable && CGPreflightListenEventAccess() && AXIsProcessTrusted() && !IsSecureEventInputEnabled();
}

static CGEventRef route(CGEventTapProxy __unused proxy, CGEventType type, CGEventRef event, void *__unused context) {
    if (type == kCGEventTapDisabledByTimeout || type == kCGEventTapDisabledByUserInput) {
        hop_tick(false);
        cursor(false);
        if (type == kCGEventTapDisabledByTimeout && available()) CGEventTapEnable(tap, true);
        return event;
    }
    unsigned code = 0;
    int x = 0, y = 0;
    unsigned kind;
    switch (type) {
        case kCGEventKeyDown: case kCGEventKeyUp: case kCGEventFlagsChanged:
            kind = type == kCGEventKeyDown ? 1 : type == kCGEventKeyUp ? 2 : 3;
            code = (unsigned)CGEventGetIntegerValueField(event, kCGKeyboardEventKeycode);
            break;
        case kCGEventLeftMouseDown: case kCGEventRightMouseDown: case kCGEventOtherMouseDown:
        case kCGEventLeftMouseUp: case kCGEventRightMouseUp: case kCGEventOtherMouseUp:
            kind = (type == kCGEventLeftMouseDown || type == kCGEventRightMouseDown || type == kCGEventOtherMouseDown) ? 4 : 5;
            code = (unsigned)CGEventGetIntegerValueField(event, kCGMouseEventButtonNumber);
            break;
        case kCGEventScrollWheel:
            kind = 6;
            x = (int)CGEventGetIntegerValueField(event, kCGScrollWheelEventDeltaAxis2);
            y = (int)CGEventGetIntegerValueField(event, kCGScrollWheelEventDeltaAxis1);
            break;
        default:
            kind = 7;
            x = (int)CGEventGetIntegerValueField(event, kCGMouseEventDeltaX);
            y = (int)CGEventGetIntegerValueField(event, kCGMouseEventDeltaY);
    }
    CGPoint p = CGEventGetLocation(event);
    bool suppressed = hop_event(kind, code, x, y, p.x, p.y, CGEventGetFlags(event));
    if (cursorHidden && !hop_wants_cursor_capture()) cursor(false);
    return suppressed ? NULL : event;
}

static void timer(CFRunLoopTimerRef __unused timer, void *__unused context) {
    bool usable = available();
    if (tap && (!usable || !CFMachPortIsValid(tap))) {
        CFRunLoopRemoveSource(CFRunLoopGetCurrent(), tapSource, kCFRunLoopCommonModes);
        CFMachPortInvalidate(tap);
        CFRelease(tapSource);
        CFRelease(tap);
        tap = NULL;
    }
    if (usable && !tap) {
        CGEventMask mask = 0;
        const CGEventType types[] = {kCGEventKeyDown, kCGEventKeyUp, kCGEventFlagsChanged,
            kCGEventLeftMouseDown, kCGEventLeftMouseUp, kCGEventRightMouseDown, kCGEventRightMouseUp,
            kCGEventOtherMouseDown, kCGEventOtherMouseUp, kCGEventMouseMoved, kCGEventLeftMouseDragged,
            kCGEventRightMouseDragged, kCGEventOtherMouseDragged, kCGEventScrollWheel};
        for (size_t i = 0; i < sizeof(types) / sizeof(types[0]); i++) mask |= CGEventMaskBit(types[i]);
        tap = CGEventTapCreate(kCGSessionEventTap, kCGHeadInsertEventTap, kCGEventTapOptionDefault, mask, route, NULL);
        if (tap) {
            tapSource = CFMachPortCreateRunLoopSource(NULL, tap, 0);
            CFRunLoopAddSource(CFRunLoopGetCurrent(), tapSource, kCFRunLoopCommonModes);
            CGEventTapEnable(tap, true);
        }
    }
    hop_tick(usable && tap && CGEventTapIsEnabled(tap));
    bool captured = cursor(hop_wants_cursor_capture());
    hop_cursor_capture(captured);
    if (!hop_wants_cursor_capture()) cursor(false);
}

static void tapThread(void) {
    CFRunLoopTimerRef clock = CFRunLoopTimerCreate(NULL, CFAbsoluteTimeGetCurrent(), 0.02, 0, 0, timer, NULL);
    CFRunLoopAddTimer(CFRunLoopGetCurrent(), clock, kCFRunLoopCommonModes);
    CFRelease(clock);
    CFRunLoopRun();
}

size_t mac_displays(double *rects, char *names, size_t limit) {
    CGDirectDisplayID ids[64];
    uint32_t count;
    if (CGGetActiveDisplayList(64, ids, &count) != kCGErrorSuccess) return 0;
    for (size_t i = 0; i < count && i < limit; i++) {
        CGRect r = CGDisplayBounds(ids[i]);
        CFUUIDRef uuid = CGDisplayCreateUUIDFromDisplayID(ids[i]);
        char *name = names + i * 40;
        if (uuid) {
            CFStringRef string = CFUUIDCreateString(NULL, uuid);
            CFStringGetCString(string, name, 40, kCFStringEncodingUTF8);
            CFRelease(string);
            CFRelease(uuid);
        } else {
            snprintf(name, 40, "%u", ids[i]);
        }
        rects[i * 4] = r.origin.x; rects[i * 4 + 1] = r.origin.y;
        rects[i * 4 + 2] = r.size.width; rects[i * 4 + 3] = r.size.height;
    }
    return MIN(count, limit);
}

static NSDictionary *keyQuery(void) {
    return @{(__bridge id)kSecClass: (__bridge id)kSecClassGenericPassword,
        (__bridge id)kSecAttrService: @"com.inputhop.app",
        (__bridge id)kSecAttrAccount: @"device-key"};
}

long mac_key_read(void *data, size_t limit) {
    @autoreleasepool {
        NSMutableDictionary *query = [keyQuery() mutableCopy];
        query[(__bridge id)kSecReturnData] = @YES;
        CFTypeRef item = NULL;
        OSStatus result = SecItemCopyMatching((__bridge CFDictionaryRef)query, &item);
        if (result == errSecItemNotFound) return 0;
        if (result != errSecSuccess) return -1;
        NSData *bytes = CFBridgingRelease(item);
        if (bytes.length > limit) return -1;
        memcpy(data, bytes.bytes, bytes.length);
        return bytes.length;
    }
}

bool mac_key_write(const void *data, size_t len) {
    @autoreleasepool {
        NSMutableDictionary *query = [keyQuery() mutableCopy];
        query[(__bridge id)kSecValueData] = [NSData dataWithBytes:data length:len];
        return SecItemAdd((__bridge CFDictionaryRef)query, NULL) == errSecSuccess;
    }
}

long mac_clip_count(void) {
    @autoreleasepool { return NSPasteboard.generalPasteboard.changeCount; }
}
long mac_clip_read(void *data, size_t limit) {
    @autoreleasepool {
        NSPasteboard *pb = NSPasteboard.generalPasteboard;
        for (NSString *type in @[@"org.nspasteboard.ConcealedType", @"com.agilebits.onepassword",
                                 @"org.nspasteboard.TransientType", NSPasteboardTypeFileURL])
            if ([pb.types containsObject:type]) return -1;
        NSData *bytes = [[pb stringForType:NSPasteboardTypeString] dataUsingEncoding:NSUTF8StringEncoding];
        if (!bytes) return -1;
        if (bytes.length > limit) return -2;
        memcpy(data, bytes.bytes, bytes.length);
        return bytes.length;
    }
}
long mac_clip_write(const void *data, size_t len, long expected) {
    @autoreleasepool {
        NSPasteboard *pb = NSPasteboard.generalPasteboard;
        NSString *string = [[NSString alloc] initWithBytes:data length:len encoding:NSUTF8StringEncoding];
        if (!string || pb.changeCount != expected) return -1;
        NSPasteboardItem *item = [NSPasteboardItem new];
        if (![item setString:string forType:NSPasteboardTypeString]) return -1;
        [pb clearContents];
        return [pb writeObjects:@[item]] ? pb.changeCount : -1;
    }
}

void mac_status(const char *value) {
    NSString *label = [NSString stringWithUTF8String:value];
    dispatch_async(dispatch_get_main_queue(), ^{ statusLine.title = label; });
}
void mac_detail(const char *value) {
    NSString *label = [NSString stringWithUTF8String:value];
    dispatch_async(dispatch_get_main_queue(), ^{ detailLine.title = label; });
}

extern bool hop_pairing_view(char *buffer, size_t limit);

@interface HopMenu : NSObject
@property(strong) NSWindow *pairingWindow;
@property(strong) NSTextField *pairingState;
@property(strong) NSButton *confirmButton;
@end
@implementation HopMenu
- (void)refreshPairing {
    if (!self.pairingWindow.isVisible) return;
    char text[1024] = {0};
    self.confirmButton.enabled = hop_pairing_view(text, sizeof(text));
    self.pairingState.stringValue = [NSString stringWithUTF8String:text];
}
- (void)confirmPairing:(NSButton *__unused)button {
    hop_action(3, self.pairingState.stringValue.UTF8String);
    [self refreshPairing];
}
- (void)closePairing:(NSButton *__unused)button {
    [self.pairingWindow orderOut:nil];
}
- (void)showPairing {
    if (!self.pairingWindow) {
        self.pairingWindow = [[NSWindow alloc] initWithContentRect:NSMakeRect(0, 0, 430, 156)
            styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskClosable
            backing:NSBackingStoreBuffered defer:NO];
        self.pairingWindow.title = @"Input Hop pairing";
        self.pairingWindow.releasedWhenClosed = NO;
        [self.pairingWindow center];
        NSView *content = self.pairingWindow.contentView;

        NSTextField *instruction = [NSTextField wrappingLabelWithString:
            @"Confirm only if the same code appears on both computers."];
        instruction.frame = NSMakeRect(20, 107, 390, 26);
        [content addSubview:instruction];
        self.pairingState = [NSTextField wrappingLabelWithString:@""];
        self.pairingState.frame = NSMakeRect(20, 57, 390, 43);
        [content addSubview:self.pairingState];
        self.confirmButton = [NSButton buttonWithTitle:@"Confirm matching code" target:self action:@selector(confirmPairing:)];
        self.confirmButton.frame = NSMakeRect(242, 14, 169, 32);
        [content addSubview:self.confirmButton];

        NSButton *close = [NSButton buttonWithTitle:@"Close" target:self action:@selector(closePairing:)];
        close.frame = NSMakeRect(151, 14, 83, 32);
        [content addSubview:close];
        [NSTimer scheduledTimerWithTimeInterval:0.2 repeats:YES block:^(NSTimer *__unused timer) {
            [self refreshPairing];
        }];
    }
    [self.pairingWindow makeKeyAndOrderFront:nil];
    if (@available(macOS 14.0, *)) [NSApp activate];
    [self refreshPairing];
}
- (void)select:(NSMenuItem *)item {
    if (item.tag == 1) {
        NSDictionary *options = @{(__bridge NSString *)kAXTrustedCheckOptionPrompt: @YES};
        AXIsProcessTrustedWithOptions((__bridge CFDictionaryRef)options);
        CGRequestListenEventAccess();
    }
    hop_action((unsigned)item.tag, "");
    if (item.tag == 2) [self showPairing];
    if (item.tag == 9) {
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 100 * NSEC_PER_MSEC), dispatch_get_main_queue(), ^{
            [NSApp terminate:nil];
        });
    }
}
@end

static NSMenuItem *add(NSMenu *menu, NSString *title, int tag, HopMenu *owner) {
    NSMenuItem *item = [menu addItemWithTitle:title action:tag ? @selector(select:) : nil keyEquivalent:@""];
    item.target = owner; item.tag = tag;
    return item;
}

void mac_startup_error(const char *message) {
    @autoreleasepool {
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
        NSAlert *alert = [NSAlert new];
        alert.messageText = @"Input Hop";
        alert.informativeText = [NSString stringWithUTF8String:message];
        [alert addButtonWithTitle:@"OK"];
        if (@available(macOS 14.0, *)) [NSApp activate];
        [alert runModal];
    }
}

static NSImage *rabbitMenuIcon(void) {
    NSImage *icon = [NSImage imageWithSize:NSMakeSize(18, 18) flipped:NO drawingHandler:^BOOL(NSRect __unused bounds) {
        NSBezierPath *rabbit = [NSBezierPath bezierPath];
        rabbit.windingRule = NSWindingRuleEvenOdd;

        [rabbit moveToPoint:NSMakePoint(7.8, 2.6)];
        [rabbit curveToPoint:NSMakePoint(4.0, 7.2) controlPoint1:NSMakePoint(5.0, 2.6) controlPoint2:NSMakePoint(3.3, 4.8)];
        [rabbit curveToPoint:NSMakePoint(5.3, 9.2) controlPoint1:NSMakePoint(4.2, 8.0) controlPoint2:NSMakePoint(4.7, 8.7)];
        [rabbit curveToPoint:NSMakePoint(4.7, 16.7) controlPoint1:NSMakePoint(3.6, 12.1) controlPoint2:NSMakePoint(2.9, 16.6)];
        [rabbit curveToPoint:NSMakePoint(8.1, 9.9) controlPoint1:NSMakePoint(6.1, 16.8) controlPoint2:NSMakePoint(7.8, 12.5)];
        [rabbit curveToPoint:NSMakePoint(11.1, 16.3) controlPoint1:NSMakePoint(8.7, 13.0) controlPoint2:NSMakePoint(9.3, 16.7)];
        [rabbit curveToPoint:NSMakePoint(10.5, 10.0) controlPoint1:NSMakePoint(12.8, 15.9) controlPoint2:NSMakePoint(11.7, 12.4)];
        [rabbit curveToPoint:NSMakePoint(13.3, 8.3) controlPoint1:NSMakePoint(11.8, 9.7) controlPoint2:NSMakePoint(12.5, 9.2)];
        [rabbit curveToPoint:NSMakePoint(15.8, 6.5) controlPoint1:NSMakePoint(14.4, 7.9) controlPoint2:NSMakePoint(15.9, 7.5)];
        [rabbit curveToPoint:NSMakePoint(10.9, 2.8) controlPoint1:NSMakePoint(15.6, 4.8) controlPoint2:NSMakePoint(13.5, 3.2)];
        [rabbit curveToPoint:NSMakePoint(7.8, 2.6) controlPoint1:NSMakePoint(9.8, 2.5) controlPoint2:NSMakePoint(8.9, 2.6)];
        [rabbit closePath];
        [rabbit appendBezierPathWithOvalInRect:NSMakeRect(10.3, 6.5, 1.7, 1.7)];

        [NSColor.blackColor setFill];
        [rabbit fill];
        return YES;
    }];
    icon.template = YES;
    return icon;
}

void mac_menu(void) {
    @autoreleasepool {
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
        NSWorkspace *workspace = NSWorkspace.sharedWorkspace;
        NSArray *off = @[NSWorkspaceWillSleepNotification, NSWorkspaceSessionDidResignActiveNotification];
        NSArray *on = @[NSWorkspaceDidWakeNotification, NSWorkspaceSessionDidBecomeActiveNotification];
        for (NSUInteger i = 0; i < off.count; i++) {
            unsigned mask = 1u << i;
            [workspace.notificationCenter addObserverForName:off[i] object:nil queue:nil usingBlock:^(NSNotification *__unused note) {
                atomic_fetch_or(&unavailable, mask); hop_tick(false);
            }];
            [workspace.notificationCenter addObserverForName:on[i] object:nil queue:nil usingBlock:^(NSNotification *__unused note) {
                atomic_fetch_and(&unavailable, ~mask);
            }];
        }
        NSDistributedNotificationCenter *distributed = NSDistributedNotificationCenter.defaultCenter;
        [distributed addObserverForName:@"com.apple.screenIsLocked" object:nil queue:nil usingBlock:^(NSNotification *__unused note) {
            atomic_fetch_or(&unavailable, 4); hop_tick(false);
        }];
        [distributed addObserverForName:@"com.apple.screenIsUnlocked" object:nil queue:nil usingBlock:^(NSNotification *__unused note) {
            atomic_fetch_and(&unavailable, ~4u);
        }];
        HopMenu *owner = [HopMenu new];
        menuOwner = owner;
        statusItem = [NSStatusBar.systemStatusBar statusItemWithLength:NSSquareStatusItemLength];
        statusItem.button.image = rabbitMenuIcon();
        statusItem.button.imagePosition = NSImageOnly;
        statusItem.button.toolTip = @"Input Hop";
        statusItem.button.accessibilityLabel = @"Input Hop";
        NSMenu *menu = [NSMenu new];
        statusLine = add(menu, @"Starting", 0, owner);
        detailLine = add(menu, @"", 0, owner);
        add(menu, @"Grant capture permissions", 1, owner);
        add(menu, @"Probe local return (Control–Option–Escape)", 10, owner);
        add(menu, @"Open pairing", 2, owner);
        NSMenuItem *edge = add(menu, @"Mac → Windows", 0, owner);
        edge.submenu = [NSMenu new];
        add(edge.submenu, @"← Left", 20, owner); add(edge.submenu, @"Right →", 21, owner);
        add(edge.submenu, @"↑ Top", 22, owner); add(edge.submenu, @"Bottom ↓", 23, owner);
        add(menu, @"Test round trip", 12, owner);
        add(menu, @"Pause", 4, owner); add(menu, @"Resume", 5, owner);
        add(menu, @"Forget Device", 6, owner);
        add(menu, @"Enable launch at login", 7, owner);
        add(menu, @"Disable launch at login", 8, owner);
        add(menu, @"Quit", 9, owner);
        statusItem.menu = menu;
        [NSThread detachNewThreadWithBlock:^{ tapThread(); }];
        [NSApp run];
        (void)owner;
    }
}
