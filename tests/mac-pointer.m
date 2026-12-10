// Run the actual event-tap callback without posting input to the desktop.
#import <ApplicationServices/ApplicationServices.h>
#include <assert.h>
static bool restoring;
static int restoreStep;
static int rearmed;
static double suppression = 0.25;

static CGError testSuppression(CFTimeInterval seconds) {
    assert(restoring);
    if (restoreStep == 0) {
        assert(seconds == 0);
    } else {
        assert(restoreStep == 1 && seconds == 0.25);
    }
    suppression = seconds;
    return kCGErrorSuccess;
}

static CGError testWarp(CGPoint point) {
    assert(restoring && restoreStep == 0 && suppression == 0);
    assert(point.x == 1583 && point.y == 450);
    restoreStep++;
    return kCGErrorSuccess;
}

static CGError testAssociate(boolean_t connected) {
    assert(restoring && connected && restoreStep == 1 && suppression == 0.25);
    restoreStep++;
    return kCGErrorSuccess;
}

static CGError testShow(CGDirectDisplayID display) {
    assert(restoring && restoreStep == 2);
    restoreStep++;
    return kCGErrorSuccess;
}

#define CGSetLocalEventsSuppressionInterval testSuppression
#define CGWarpMouseCursorPosition testWarp
#define CGAssociateMouseAndMouseCursorPosition testAssociate
#define CGDisplayShowCursor testShow
#import "../native/mac.m"

static int expectedX, expectedY, received;
bool hop_event(unsigned kind, unsigned code, int dx, int dy, double x, double y, uint64_t flags) {
    assert(kind == 7 && dx == expectedX && dy == expectedY);
    received++;
    return true;
}
bool hop_wants_cursor_capture(void) { return true; }
void hop_cursor_capture(bool captured) { assert(captured); }
void hop_tick(bool available) {}
bool hop_take_return_position(double *x, double *y) {
    if (!restoring) return false;
    *x = 1583;
    *y = 450;
    return true;
}
void hop_return_position_applied(double x, double y) {
    assert(restoreStep == 3 && suppression == 0.25);
    assert(x == 1583 && y == 450);
    rearmed++;
}
void hop_action(unsigned action, const char *value) {}
bool hop_pairing_view(char *buffer, size_t limit) { return false; }

int main(void) {
    cursorHidden = true;
    const CGEventType types[] = {kCGEventMouseMoved, kCGEventLeftMouseDragged,
        kCGEventRightMouseDragged, kCGEventOtherMouseDragged};
    for (int i = 0; i < 256; ++i) {
        CGEventType type = types[i % 4];
        CGPoint location = CGPointMake(i < 200 ? 800 : 3, 450);
        CGEventRef event = CGEventCreateMouseEvent(NULL, type, location, kCGMouseButtonLeft);
        assert(event);
        expectedX = i < 128 ? 12 : -12;
        expectedY = i % 2 ? -4 : 4;
        CGEventSetIntegerValueField(event, kCGMouseEventDeltaX, expectedX);
        CGEventSetIntegerValueField(event, kCGMouseEventDeltaY, expectedY);
        assert(route(NULL, type, event, NULL) == NULL);
        CFRelease(event);
    }
    assert(received == 256);
    restoring = true;
    assert(!cursor(false));
    assert(restoreStep == 3 && !cursorHidden);
    assert(rearmed == 1);
}
