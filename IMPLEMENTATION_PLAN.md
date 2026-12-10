# Input Hop implementation plan

Use the MacBook’s keyboard, mouse, and trackpad on a Windows 10 PC over Wi-Fi. Move across a screen edge to switch computers. If the connection fails during a drag or shortcut, restore local control automatically. When the connection returns, make the PC available at the edge again.

The MacBook always supplies the input. Both computers share plain-text clipboard changes. While Windows has control, Shift–Command–4 saves the entire Windows monitor under the pointer as a PNG on the Windows Desktop. While the Mac has control, macOS handles its usual shortcuts.

## What Max installs

- A Mac menu-bar app and a Windows 10 notification-area app. Both run as the signed-in user. Each offers launch at login.
- In setup, pair the two computers once. Choose the facing display edges. Show a simple diagram and let Max test a round trip.
- In daily use, the menus show the peer name and current state. Show the specific cause when sharing needs attention. Provide Pause, Resume, and Forget Device.
- Reserve **Control–Option–Escape** on the Mac during remote control as the proposed emergency return shortcut. Verify availability in setup. It must work without a reply from Windows.
- Keep v1 focused on two computers and their ordinary, unlocked desktops. Use Input Leap’s edge switching as the behavioral reference. [Input Leap](https://github.com/input-leap/input-leap)

## Design around interruptions

Use one Rust workspace with a shared session core and one small platform adapter per executable. Keep network ownership, retry policy, and protocol decoding in the core. Keep event capture on macOS and event injection on Windows. The PC never needs a global keyboard hook.

Have Windows initiate one long-lived TLS 1.3 connection to the Mac. This keeps the Windows installation free of inbound firewall rules. Advertise the Mac with DNS-SD on the LAN. Also accept a Mac hostname or address in Windows setup. Rediscover the Mac after interface changes. Treat addresses as hints and the paired key as identity.

Use TCP with low-latency writes. Its ordered delivery suits key transitions and drag operations. The app must still decide when delayed input is too old to apply. A successful socket write says nothing about the Windows input path.

| Situation | Required behavior |
| --- | --- |
| PC offline or busy during handoff | Keep input on the Mac until the PC confirms readiness for this handoff. Cancel a pending handoff on new local typing, clicking, or movement away from the edge. |
| Wi-Fi drops during a drag | Restore the Mac cursor. Release the buttons and keys Input Hop pressed on Windows. Discard pending input. |
| Wi-Fi returns or the address changes | Reconnect, authenticate, and return to Ready. Require a new edge crossing before forwarding input. |
| Either computer sleeps, locks, or changes users | End remote control and clipboard sharing. Recheck the desktop, permissions, network, and display layout after wake or unlock. |
| Permission, capture, or injection fails | Return control to the Mac. Recover automatically when the platform permits it. Show the required action for permission or desktop restrictions. |
| The user chooses Pause or Quit | Restore local use immediately. Respect the choice through retries. Launch-at-login and crash recovery must distinguish Quit from unexpected exit. |

### Pairing and session ownership

1. Generate a persistent device key on each computer. Protect it with macOS Keychain or Windows user-scoped DPAPI.
2. Open pairing only from a local setup action. Use TLS with proof of possession of both device keys. Display the same comparison code on both screens, derived from the completed TLS handshake. Limit attempts and expire the pairing window. [TLS exporter](https://docs.rs/rustls/latest/rustls/struct.ConnectionCommon.html#method.export_keying_material)
3. Require local confirmation on both computers. Save both peer identities before enabling sharing. On reconnect, require the pinned peer key. Reject changed keys until Max pairs again. Keep early data disabled.
4. Use bounded, versioned frames. Give each connection a fresh session ID and each handoff a fresh control ID. Only the current authenticated connection can own a handoff. Retire the old connection and its queued work before activating a replacement.
5. Bind input, clipboard, and screenshot requests to their permitted direction and state. Forget Device closes the session and removes trust. Show incompatible versions as an actionable status.

### Edge switching and keyboard behavior

- Read actual display bounds from both systems. Choose one exposed edge segment on each computer. If the saved edge is unavailable, use an exposed edge on the same side. Keep internal monitor boundaries available for ordinary movement. Map entry by fractional position along the chosen segment.
- Enter only when the pointer moves outward with all keys and buttons up. Place the cursor just inside the destination. Require inward movement before arming the return edge. This avoids bouncing between displays.
- During remote control, collect pointer deltas while suppressing local cursor movement. Use the actual Windows pointer position to detect the return edge. Check outward intent at that edge. Recompute geometry when a display changes.
- Send physical key transitions, including left and right modifiers, extended keys, and repeats. Let Windows apply its selected keyboard layout. Propose Control → Ctrl, Option → Alt, and Command → Windows. Test actual copy and paste shortcuts on both systems.
- Support click, double-click, drag, and vertical and horizontal scrolling. Keep an ordinary drag on its current computer until the button comes up. Emergency return always wins.
- Intercept only the app’s shortcuts while Windows has control. Consume the trigger and balance any modifier transitions already sent. Verify that a screenshot leaves both the Windows Start menu and the Mac screenshot selector closed.
- On return, make the Mac cursor visible and usable immediately. Discard repeats from remote-held keys until physical release. Prevent an old key-up or button-up from completing an action on the Mac.

### Detect a broken session and recover

- Run the macOS event tap on a dedicated run loop. The callback only checks routing and hands events to a bounded queue. The local return shortcut changes routing immediately. Keep network, UI, file, and clipboard work outside the callback.
- Probe actual capture and suppression during setup. Handle tap timeout by restoring local control and re-enabling the tap. Recheck permissions after wake. Respect user-disabled access and macOS secure input. Use a stable app identity for local installs and updates. [Apple event taps](https://developer.apple.com/documentation/coregraphics/cgevent/tapenable(tap:enable:)) · [Local network privacy](https://developer.apple.com/documentation/technotes/tn3179-understanding-local-network-privacy)
- Inject input with Win32 `SendInput` on the interactive Windows 10 desktop. Check how many events Windows accepts. Track the successfully injected prefix after a partial result. Stop forwarding on failure. Detect lock and session changes. Elevated windows and secure desktops can block user-level input. [Windows input restrictions](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-sendinput) · [Session notifications](https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtsregistersessionnotification)
- Keep the pressed keys and buttons for the current handoff in memory. On return, timeout, or disconnect, release only the inputs the app owns. Make cleanup repeatable. If the desktop blocks cleanup, retry on the next usable desktop before accepting control.
- Exchange a fresh challenge and response every 500 ms. Complete the response through the input worker, including its latest applied input sequence. Check worker progress on both computers. An idle keyboard is healthy. A socket thread answering for a stalled input worker is insufficient.
- Expire control independently on each machine after two seconds without a fresh round trip. Use local monotonic deadlines. Check expiry before applying buffered events, including after a suspended worker resumes. Disable Mac suppression when its deadline expires, even if the networking worker stalls.
- Preserve key, button, scroll, and command order. Coalesce only consecutive motion between those events. Flush motion before a click or screenshot. Bound queue size and outstanding input age. Start with 250 ms for unapplied input during active use. On overflow or excessive delay, end the handoff and discard the queue.
- While input is active, acknowledge each applied batch promptly. Measure outstanding age on the sender’s clock. Check the receiver’s local deadline before processing each batch. The slower idle heartbeat cannot measure interactive latency.
- Retry immediately after a network or wake notification. Otherwise use a single retry loop with jitter and a five-second maximum delay. Cancel obsolete attempts. Keep clipboard payloads, screenshot encoding, and disk writes off the input path.
- For unexpected exits, use the per-user login supervisor on each OS. Test macOS launchd and Windows Task Scheduler restart-on-failure with the installed executables. Keep intentional Quit successful and rate-limit repeated crashes.
- Record bounded local diagnostics with session transitions, last acknowledged sequence, round-trip time, queue age, and the recovery reason. Omit keystrokes, clipboard contents, and screen images.

## Share plain text in both directions

Observe the Mac pasteboard change count and Windows clipboard notifications while the paired session is ready. Share new plain text regardless of which computer has control. Preserve Unicode, multiline text, and intentional repeated copies. Ignore file and image formats. Skip text explicitly marked confidential by the source app. [Mac pasteboard](https://developer.apple.com/documentation/appkit/nspasteboard/) · [Windows clipboard](https://learn.microsoft.com/en-us/windows/win32/dataxchg/using-the-clipboard)

Use one bounded clipboard transfer at a time in each direction. Send it over a separate authenticated connection tied to the live input session. Start with a 1 MiB UTF-8 limit. Leave the destination clipboard intact on oversize, unsupported format, or failed transfer. Indicate when a copy exceeds the limit.

Tag updates with a logical revision and origin device. Break equal revisions by device ID so simultaneous copies converge. Record each local clipboard change before applying pending remote updates. Mark writes made by Input Hop to prevent echoes. Retry a busy clipboard briefly. Apply only a complete, still-current update. Baseline both clipboards on reconnect and share subsequent copies.

## Save the Windows monitor under the pointer

Interpret **Shift–Command–4** on the Mac only while Windows has control. On the first key-down, send a single capture command in input order. Ignore key repeats. Give the command a unique ID. Never retry a capture automatically after a disconnect.

On Windows, resolve the monitor from the applied cursor position when processing the command. Snapshot its full physical-pixel bounds, including the taskbar. Use per-monitor DPI awareness and handle negative coordinates and portrait displays. Start with Win32 screen capture and a PNG encoder. Freeze the target before dispatching background work. Keep all image data on Windows. [Windows screen capture](https://learn.microsoft.com/en-us/windows/win32/gdi/capturing-an-image)

Resolve the current user’s Desktop through `FOLDERID_Desktop`, including a redirected Desktop. Write a complete PNG under a unique timestamped name without overwriting files. Report success after the file exists. Report a save error without interrupting input. If confirmation is lost, show that the result is unknown. [Windows known folders](https://learn.microsoft.com/windows/win32/shell/known-folders)

## Build order and exit tests

Complete each milestone through its normal entry point. Before consequential changes, read Max’s verification playbook. Write a failing test for each consequential invariant, then implement it. Use an injected clock and transport for deterministic fault tests. Use real sockets and native apps for integration checks.

| Milestone | Build | Evidence required to proceed |
| --- | --- | --- |
| 1. Prove native control | Build a local Mac capture-and-return probe and a Windows 10 injection probe. Record the actual OS builds, layouts, and monitor arrangement. | In TextEdit, prove local suppression and emergency return. In Notepad, observe typed text, modifier release, and pointer drag. Verify the screenshot chord can be claimed during Mac suppression. |
| 2. Connect the pair | Add mutual pairing, discovery, manual address, and session lifecycle. | On the actual LAN, pair once and reconnect after an address change. Reject a changed key, an unconfirmed peer, and an obsolete connection. Verify Forget Device blocks reconnect. |
| 3. Cross the edge | Implement handoff, keys, movement, scrolling, cleanup, and recovery. | Type in Notepad while TextEdit stays untouched. Cross back and type in TextEdit. Disconnect during Shift and during a drag. Verify both machines accept ordinary input afterward. |
| 4. Share text and save screenshots | Add the two features independently after input recovery passes. | Copy and immediately paste Unicode and multiline text both ways. Exercise simultaneous copies, clipboard contention, and the size limit. Hold the screenshot chord and verify exactly one PNG. Open it and check its pixels, dimensions, monitor, and location. |
| 5. Install and test unattended recovery | Package the Mac app and a Windows 10 per-user executable. Add login startup, status, and local diagnostics. | Install outside the build folders. Reboot both computers. Run the fault matrix and endurance test below on these installed builds. |

### Acceptance on Max’s two computers

These are proposed acceptance targets. Measure them on the actual MacBook and Windows 10 PC. A test window should report real received input and show current modifier and button state.

| Exercise | Pass condition |
| --- | --- |
| Disable Wi-Fi, silently blackhole traffic in either direction, stall an input worker, or sleep either machine mid-shortcut | A running Mac restores local control within two seconds plus 250 ms scheduling tolerance. After wake, local input works immediately. Windows clears held input when its desktop is usable. Old input never replays. |
| Restore Wi-Fi, renew the address, unlock, or wake the peer | Within ten seconds after both desktops and the LAN are usable, a fresh edge crossing works. Neither app requires a manual restart or another pairing. |
| Kill either process while holding a modifier or dragging | Recover user control. Verify actual Windows key and button state after relaunch. A dead process cannot run cleanup. If Windows retains an injected press, resolve it before calling crash recovery complete. |
| Revoke access, open an elevated Windows app, disable the Mac tap, or unplug the configured monitor | The Mac remains usable. Status identifies the blocker as precisely as the OS permits. Sharing resumes when permissions and the configured edge are available. |
| Stress movement while copying large text and saving screenshots | Clicks land at the intended location. Modifiers stay balanced. Under normal Wi-Fi, target a 95th-percentile input-to-applied-ack round trip below 50 ms. Measure on one clock. |
| Capture each Windows monitor with distinct test patterns | Each PNG contains only the selected monitor at its native dimensions. Verify mixed scaling, redirected Desktop, filename collisions, and a denied write. Failure leaves no partial final PNG. |
| Run through a working day | Complete an eight-hour soak with at least 20 interruptions, including sleep and Wi-Fi loss. Require zero manual app restarts, stuck keys, duplicated actions, and surprise focus changes. Preserve counts and recovery times. |

## Next session

> Follow Max’s AGENTS.md and read this plan. Confirm Windows runs 0.1.15 and Mac runs 0.1.17. Confirm the Mac can cross again after an input timeout. Test return after a monitor change, then cut Wi-Fi during a drag and shortcut. Verify Windows releases held input. Test reconnect after sleep and an address change. Check clipboard both ways and confirm the screenshot arrives on the Windows Desktop. Record the results here. Keep release acceptance open until the installed pair passes the eight-hour test.

## Implementation record

**Release acceptance is open.** Both installed apps must pass the eight-hour test on Max’s computers. The local recovery tests use a simulated clock and receiver. They do not measure either desktop, Wi-Fi, or wake behavior.

| Milestone | Implemented and verified locally | Installed hardware checks still open |
| --- | --- | --- |
| 1. Native control | Built the Mac capture probe and compiled the Windows Notepad probe. Automated Mac routing tests cover emergency return, held-key repeats, and one capture command per chord. The Mac reports macOS 15.6.1 (24G90), U.S. input, and one built-in display at logical bounds (0, 0, 1728, 1117). | Grant capture permissions and run the TextEdit probe. Check the screenshot key and emergency shortcut with the actual keyboard. Record the Windows 10 build, keyboard layout, and display arrangement. Run the Notepad injection and drag probe. |
| 2. Connect the pair | Built DNS-SD discovery, manual addressing, mutual TLS 1.3, code confirmation, peer pinning, and Forget Device. A real loopback test proved both TLS identities and the shared comparison code. A second test used the same keys to reconnect on a different local socket address. | Pair over the actual LAN. Verify discovery and manual addressing. Try a changed key, an unconfirmed peer, an obsolete connection, and reconnect after Forget Device. |
| 3. Cross the edge | Built handoff readiness, physical key and button transitions, scroll, motion, cursor placement, and local recovery. Tests cover covered monitor edges, expired input, cleanup retries, and stale input. A live loopback socket stopped answering, then the receiver released held Shift and the left button. | Verify typing in each app and both directions of edge switching. Cut Wi-Fi while holding a shortcut and during a drag. Verify local Mac input and actual released Windows inputs. Test traffic blackholes, worker stalls, sleep, address renewal, display changes, lock, and permission revocation. Time each recovery. |
| 4. Share text and save screenshots | Built the separate authenticated clipboard connection and the PNG capture command. Tests cover Unicode and multiline text, revision conflicts, repeated copies, oversize rejection, and one capture command per chord. Loopback transferred 1 MiB in both directions simultaneously. The Windows capture and clipboard code compiled. | Copy and paste on both desktops. Check busy clipboard retries, confidential and unsupported formats, and the 1 MiB limit. Hold the screenshot chord and verify exactly one PNG. Check pixels, mixed scaling, negative coordinates, portrait, redirected Desktop, denied saves, and both system shortcut menus. |
| 5. Install and test unattended recovery | Built a signed-for-local-use arm64 Mac app and a Windows x64 executable. Added login startup, a bounded diagnostic log, and a Windows held-input journal for process crashes. Verified the Mac bundle signature and executable formats. | Install outside the build folder and reboot both computers. Verify launch at login, intentional Quit, crash restart, and cleanup after killing either process mid-drag or mid-shortcut. Run the fault matrix and complete the eight-hour test with at least 20 interruptions. |

### Install the test builds

1. Copy `dist/Input Hop.app` to Applications on the Mac. Copy `dist/Input Hop.exe` to a stable per-user folder on Windows 10.
2. Open both apps as the signed-in user. On the Mac, choose **Grant capture permissions** in the Input Hop menu.
3. On the Mac, select **Probe local return** and switch to TextEdit. Test Control–Option–Escape before pairing.
4. On Windows, choose **Pause** and then **Probe input in Notepad**. Resume after checking the typed letter, drag, and released inputs.
5. Choose **Open pairing** on both computers. Confirm the matching code in each pairing window.
6. If discovery fails, choose **Set Mac hostname or address** in the Windows tray. Enter the Mac’s LAN hostname or address.
7. Choose facing edges in the two menus. The defaults put Windows on the Mac’s right.
8. Choose **Test round trip** from the Mac menu. Cross to Windows, then cross back.
9. Enable launch at login in both apps. Reboot to start the installed test.

The local Mac package uses an ad hoc signature. macOS may ask for capture permissions again after a rebuild. The package script accepts an existing signing identity through `INPUT_HOP_SIGN_IDENTITY`. The Windows build is unsigned.

### Verification evidence and records

- All 20 automated tests passed for 0.1.7. Formatting and lint checks passed on the Mac and the Windows x64 target. Both optimized builds succeeded.
- The Mac bundle passed strict signature verification. The Windows build is a GUI executable and uses Windows system libraries.
- Mac executable SHA-256 `fde15649c8f516972207a22db94d327ad58fb14057317b0bbe31c64b4be87766`
- Windows executable SHA-256 `d702386312c525ac03a12f55c857f17a077ae12fa8a4741494953fe2590d1656`
- Recovery tests use the production lease, input deadline, and held-input tracking. Extending the lease by one millisecond made the deadline regression test fail.
- The local socket tests ran outside the command sandbox because the sandbox denied loopback binding. They used this Mac in both roles.
- Mac diagnostics are in `~/Library/Application Support/Input Hop/diagnostics.log`. Windows diagnostics are in `%LOCALAPPDATA%\Input Hop\diagnostics.log`.
- Record the two installed build hashes and test start and end times. For each interruption, record how it was induced, time to local return, time to reconnect, and actual Windows modifier and button state.
- Record the latency, number of interruptions, manual restarts, stuck inputs, duplicate actions, and unexpected focus changes. Leave acceptance open until both installed apps meet every target.

### First LAN attempt

The Windows log recorded 436 attempts that reached the pairing gate. The Mac log also showed incoming connections at that gate. Neither log recorded Ready. The logs do not establish when either pairing window opened or whether Windows released held inputs.

The earlier build could consume pairing attempts while the other computer was still waiting for local setup. Input Hop 0.1.1 checks both pairing windows before consuming an attempt. A regression test covers that rule. Install 0.1.1 on both computers before retrying. The wire protocol changed. Release acceptance remains open.

The Mac later ran the verified 0.1.1 build and rejected incoming connections at the protocol version check. Check the running Windows executable before retrying pairing. **Open pairing** arms a two-minute window and updates the menu status. Reopen the menu to read the status and compare the code.

With both updated builds, Windows reported a successful TCP connection to the Mac on port 47273. The Mac also observed an established connection from the Windows PC. A later attempt still stopped at the pairing gate. The logs contain no confirmation that both pairing windows were open at once. Pairing and recovery acceptance remain open.


### Pairing window

The Mac had a live connection from Windows but still had no saved peer. The cursor stayed local. In 0.1.2, **Open pairing** opens a window with the current state and a button to confirm the matching code. A second process now shows an error before it can display an inactive menu. Both builds passed compilation and automated tests. The pairing window, first edge crossing, and reliability test still need verification on the installed machines.

On the installed 0.1.2 builds, both pairing windows appeared and displayed the same code. The Windows instructions clipped at the observed display scale. The screenshot proves the comparison step. Confirm mutual pairing and a fresh edge crossing before running the fault matrix.

Both installed apps confirmed the matching code and saved the pair. The Mac then reported that input capture was unavailable, so the first edge crossing remains open. Check Accessibility and Input Monitoring for the installed Mac build, then verify that the same pair reaches Ready.

Both macOS capture permissions appeared enabled in System Settings. The OS privacy log showed that the saved Accessibility grant matched an older build's signature. The current installed app needs a new Accessibility grant. This finding supersedes the earlier advice to toggle the switch.


### Exclusive control

After restoring Mac Accessibility access, both installed apps reached Ready. The Mac log shows completed handoffs followed by several reversals within one second. Max observed the cursor moving on both screens during some handoffs. This fails the installed control check.

In 0.1.3, Windows waits for the Mac to acquire native cursor capture before placing the pointer. The Mac restores its cursor and previous foreground app on return. Both sides require the pointer to move 16 pixels inside the display before arming another crossing. Automated tests verified the capture gate and input release after capture loss.

Verify the installed build with TextEdit active on the Mac and Notepad active on Windows. Type and move the pointer on each side. Confirm that only the active desktop responds. Then check emergency return, Wi-Fi loss, sleep, and address changes. Release acceptance remains open.


The installed 0.1.3 apps reached Ready, and macOS reported an enabled Input Hop event tap. The Mac did not log an attempted handoff during the reported failure. A regression test reproduced a blocked edge when the tap first sees a modifier release. Mac 0.1.4 reads actual left and right modifier flags and tolerates small pointer movement during edge negotiation. The update logs each detected or canceled edge crossing. Retest with Mac 0.1.4 and the existing Windows 0.1.3 executable.


The installed Mac 0.1.4 log now confirms edge detection and a Windows readiness reply. The Mac then timed out waiting for exclusive cursor capture. Version 0.1.5 opens a native Mac control panel and keeps the connection responsive while waiting for foreground activation. It logs separate messages for failure to acquire foreground, lock the pointer, or hide the pointer. No live confirmation yet. Retest with Mac 0.1.5 and the existing Windows 0.1.3 executable.


On the installed Mac 0.1.5 build, three handoffs reached the capture step. macOS did not grant foreground focus on any attempt. Version 0.1.6 removes that foreground dependency. It opts the app's own WindowServer connection into background cursor control, hides the Mac pointer, and parks it while routing motion to Windows. It restores the pointer and resets the connection option on return. A disposable process on the test Mac verified that the WindowServer accepts and resets the option. The option uses an undocumented macOS interface. The installed desktop handoff and eight-hour acceptance test remain open.


### Pointer tracking

The installed 0.1.6 build crossed to Windows and returned at least twice. During a later handoff, Windows kept acknowledging motion until the peer disconnected. Max reported irregular speed and direction, followed by a stuck pointer. The log does not show a lease or acknowledgement timeout during that handoff.

Version 0.1.7 forwards the change between successive Mac cursor positions. It resets the position baseline when moving the hidden cursor and filters queued positions from before the move. Windows positions the cursor directly to avoid applying pointer acceleration twice. Persistent outward motion at the return edge can now return control even before the pointer moves inward far enough to arm the ordinary return. Tests cover motion direction, fractional motion, stale positions, and deliberate return. Verify live pointer movement, drag, and emergency return before resuming the installed fault matrix.

### Exclusive pointer movement review · Mac 0.1.8 with Windows 0.1.7

Max observed the pointer disappearing about 15% across the Windows display. The installed Mac 0.1.7 logged timely Windows acknowledgements during three handoffs. These logs show delivery but cannot establish pointer visibility or actual displacement.

The review traced the Mac event tap, movement delivery, Windows positioning, and return at the configured edge. The Mac callback replaced the movement from each event with differences between hidden cursor positions. Those positions depended on recentering while the same callback suppressed the movement. Input Leap explicitly passes Mac movement to local applications so its recentering takes effect. Its Windows desktop code supports absolute placement. See [Mac motion](https://github.com/input-leap/input-leap/blob/master/src/lib/platform/OSXScreen.mm#L1863-L1877) and [Windows positioning](https://github.com/input-leap/input-leap/blob/master/src/lib/platform/MSWindowsDesks.cpp#L457-L465).

Version 0.1.8 keeps remote motion suppressed locally. The Mac sends movement from each event and parks the pointer once at handoff. Windows owns the visible position. The change removes the Mac travel zone, repeated warps, timestamp cutoff, and position reconstruction. The Windows 0.1.7 executable and pairing protocol remain compatible.

The native regression test in tests/mac-pointer.m feeds 256 Quartz events to the production callback without posting desktop input. It covers ordinary movement and three drag types, with fixed and jumping local coordinates. The old callback attempted a forbidden warp and failed. The new callback delivered every expected displacement and suppressed every event. Run with `clang -fobjc-arc tests/mac-pointer.m -framework AppKit -framework ApplicationServices -framework Carbon -framework Security -o target/mac-pointer-test && target/mac-pointer-test`. All 19 Rust tests passed. Formatting, both platform lint checks, optimized Mac packaging, signature verification, and the installed binary hash check passed. Installed Mac SHA-256: a16ff9592c77e5088904fbb3c821deb87a6ffdf43a9572aa0d8d180cfe60a0e2.

Pending on hardware: verify a full-width visible sweep, reverse movement, drag across the screen, and edge return on the physical Windows monitor. Verify loss of Wi-Fi during a drag and shortcut, followed by sleep and address-change recovery. Release acceptance stays open until the installed pair passes the eight-hour reliability test.

### Immediate return at the Windows edge · 0.1.9

The installed 0.1.8 Mac log shows repeated successful handoffs and returns from Windows. Some returns followed within 5–8 ms. The 0.1.7 return gate could accept a single outward movement of at least 40 pixels while still at entry. A regression test reproduced this case on the old gate. Windows now waits until the cursor moves at least 16 pixels inward before it can return at the edge. A held input still prevents edge return. Control–Option–Escape remains available from the Mac.

The Mac disconnects movement from its hidden pointer for the duration of Windows control. It reconnects movement during recovery. This removes the warp at handoff, which could interfere with the first motion samples. A background test process on this Mac successfully enabled background cursor control, disconnected and reconnected movement, then reset the option. The native event test and all 19 Rust tests passed. Formatting and lint checks passed for both targets. The regression test failed before the fix and passed after it.

Pending on hardware: verify that 0.1.9 moves past the Windows entry edge, crosses the whole monitor, and returns deliberately. Run the recovery checks and eight-hour reliability test on both installed apps before release acceptance.

### Cursor return and intermittent disconnects · Mac 0.1.10

Max reported that normal handoffs mostly work. The installed Mac log shows six abrupt socket closures during Windows control, with new sessions ready within 700 ms. The latest Mac log cannot distinguish a Windows input timeout, a Windows desktop interruption, or a network break. The current Windows diagnostics are pending. The 250 ms input limit has stayed in place.

The Mac now positions the pointer 16 points inside the configured edge before showing it. A deliberate return uses the position along the Windows edge. Other returns use the original crossing position. A canceled handoff or local probe leaves the current Mac pointer position alone.

The return test failed before the fix and passed afterward. It verifies inset placement, position along the edge, and no relocation after a canceled handoff. All 20 Rust tests and the native movement test passed. Both target lint checks passed. The signed Mac build is in dist. The Windows 0.1.9 app works with this protocol. Mac build SHA-256 is bef4ad1308b7934328e347c9b23b2de37294b3754237f316726dae0c3ec802ab.

Verify the Mac pointer return on both installed apps. Keep the dropout investigation and hardware recovery checks open. Release acceptance requires the eight-hour reliability test.

### Windows pointer visibility and text selection · Windows 0.1.11

Max reported that the Windows cursor becomes invisible while still active and that drag selection fails in the Windows terminal. Recent Mac diagnostics show sustained Windows input acknowledgements and normal edge returns. The log cannot identify the cursor visibility state or prove that Terminal received drag events.

The receiver now submits absolute mouse movement through SendInput during remote control. This gives applications mouse movement in the same input stream as button presses and releases. Movement uses virtual desktop pixels without applying Windows relative acceleration. Windows logs cursor visibility flags and mouse presence when the flags change. It leaves cursor appearance and accessibility settings to Windows. See [Win32 mouse input](https://learn.microsoft.com/en-us/windows/win32/api/winuser/ns-winuser-mouseinput) and [cursor visibility flags](https://learn.microsoft.com/en-us/windows/win32/api/winuser/ns-winuser-cursorinfo).

All 21 Rust tests passed. Formatting, lint on both targets, and the optimized Windows x64 build passed. The new geometry test detected a deliberate rounding error. The Windows 0.1.11 executable works with the existing Mac protocol. Its SHA-256 is cb31e41db2cdbd25539d6890e47861e5a195cff225249feaad79c4ee78eef78d.

On Windows 10, verify pointer visibility while moving and after typing. Select text by dragging in both Terminal and Notepad. Verify movement speed, edge return, and drag recovery after Wi-Fi loss. If visibility fails, collect the current Windows diagnostics and check whether Windows has a physical mouse and whether the symptom also appears on the physical monitor. The eight-hour reliability test remains open.

On December 9, the Mac still ran 0.1.9 when Max reported a snag at the return edge. The signed 0.1.10 bundle replaced it in Applications and the backup preserved 0.1.9. The installed hash matched the verified build. The new process reported capture unavailable. macOS diagnostics confirm that the existing Input Monitoring grant still identifies the previous signature. Reauthorize Input Monitoring before measuring the installed return. The hardware check remains open.

### Mac pointer pause after return · 0.1.12

The active 0.1.10 build logged seven orderly returns after capture permissions were restored. Max still felt a snag. The Mac was reconnecting physical motion and then warping the pointer. The warp can briefly suppress hardware movement. The updated return moves the hidden pointer to the destination, reconnects movement, then shows it. [SDL macOS cursor handling](https://github.com/libsdl-org/SDL/blob/main/src/video/cocoa/SDL_cocoamouse.m)

The native regression test failed on the old call order and passed with the fix. All 21 Rust tests, both lint targets, and Mac packaging and signature checks passed. Mac 0.1.12 was installed and launched from Applications. The installed SHA-256 is 564dbfb3886dba3e2c4c707bd1c0030f07ef284561a26aeca5ab586063855feb. The physical return test and eight-hour acceptance remain open.

The installed 0.1.12 logs confirm four Windows-to-Mac returns after capture permissions were restored. Max still felt a brief pause. The native test verifies call order. It does not measure real movement after the return. The reported pause remains open. Measure when the Mac pointer lands and when physical motion resumes before changing the return again.

### Measured pause after Mac return · 0.1.13

A read-only timing probe captured a physical return on 0.1.12. The cursor moved to its Mac destination 9 ms after the return log message. The next motion appeared at 260 ms, a 251 ms gap after placement. That matches the macOS warp suppression interval. Reconnecting motion after the warp did not clear it on this Mac. [Wine macOS warp handling](https://github.com/wine-mirror/wine/blob/master/dlls/winemac.drv/cocoa_app.m#L1044-L1064)

The Mac disables the interval only around cursor placement and then restores its default. The native test failed before the change and passed after it. All 21 Rust tests and both lint checks passed. The signed local build is installed and the hash is 3857d2ca812edaa8a864d7bf8427505e757755e1d30f84e36aed30c5b9d9b770. Reauthorize Input Monitoring and compare the post-placement gap on 0.1.13. Release acceptance stays open.

Max confirmed that the installed 0.1.13 build returns without the snag. The timing probe showed repeated movement within 16 ms of the return log message and throughout the next 355 ms. It did not show the previous 251 ms gap. The app logged four completed returns after capture permissions were restored. This closes the Mac return pause. The Windows visibility and selection checks, interruption checks, and eight-hour reliability test remain open.

### Live input timeouts after Mac 0.1.13

On December 9, Max reported a brief connection drop. The Mac logged input acknowledgement timeouts at 2129661, 2131800, and 2181799 ms. The same paired PC returned to Ready after 802, 385, and 275 ms, respectively. Another connection closed from the peer at 2188998 ms and returned to Ready after 415 ms. The preceding five-second sample had a 206 ms input-to-acknowledgement p95, compared with 25–30 ms earlier. A subsequent edge crossing worked without new pairing. These logs confirm automatic reconnect and do not identify why the acknowledgement stopped arriving. Correlate the Windows log with the input sequences before changing the existing recovery deadlines. Verify whether Windows released any held input. The eight-hour reliability test remains open.

The Windows log contains ten recent stale-input rejections. The Windows handoff at 3948689 ms matches the Mac handoff at 2180650 ms. Windows rejected stale input at 3949794 ms, and the Mac timed out at 2181799 ms. The elapsed times from handoff agree within 44 ms. Windows returned to Ready automatically. This evidence identifies freshness expiry during control. It does not show why the underlying delivery slowed.

Windows 0.1.14 refreshes tokens every 25 ms. The prior 75 ms refresh could consume up to 75 ms of the 250 ms freshness budget before network delay. The update keeps both 250 ms safety cutoffs. The regression test failed under the old cadence and passed under the new cadence. All 22 Rust tests, lint on both targets, and the optimized Windows x64 build passed. Windows executable SHA-256 is ec980f3c27acd7723f8660537432fc16e74fba959fec8a338dd20047990a043d.

Pair Windows 0.1.14 with the installed Mac 0.1.13 build using the saved pairing. Repeat normal use and intentional Wi-Fi loss, then compare timeout frequency and verify held-input cleanup. Release acceptance remains open.

A later incident repeatedly reached Ready and lost the connection roughly 200 ms after authentication. The Windows connection retried about every five seconds. These attempts ended before any input handoff, so they differ from the earlier stale-input timeouts. The saved pairing authenticated successfully. The fresh Windows diagnostics are pending. If Windows reports an unavailable configured edge, select the same return edge again to bind it to the current monitor.

The fresh Windows log confirmed "Configured display edge unavailable" roughly 200 ms after each successful handshake. Windows 0.1.15 prefers the saved monitor and falls back to an exposed edge on the same side if that monitor is unavailable. It declines the session before Ready if no edge exists. The saved choice remains in place for when the monitor returns. The regression test failed before the fallback and passed afterward. All 23 Rust tests, both lint checks, and the optimized Windows build passed. Windows executable SHA-256 is 2d0b30625779b6fa037a1dca1a3020813813150dcaca374c3ff93aa4ff3357fd. Verify reconnect with the installed PC and repeat after sleep or a monitor layout change. Release acceptance remains open.

### December 9 wrap verification

All 23 Rust tests and the native Mac pointer test passed. Formatting, lint, and optimized compilation passed for both targets. The installed Mac 0.1.13 passed signature verification. Its log shows normal crossings since the reconnect loop. The Windows version in those crossings remains unconfirmed.

The rebuilt Windows 0.1.15 test executable is `dist/Input Hop 0.1.15.exe`. Its SHA-256 is 8dcb19a57f6f7f192c0a4be307f85dea73b003b806892a47304c08d0c851193b. The earlier build hash remains in the implementation record. Release acceptance remains open.

### Mac edge after a brief connection drop · 0.1.16

The Mac logged an input acknowledgement timeout at 3579148 ms and returned to Ready 198 ms later. It logged repeated requests to move inward before it accepted a fresh crossing 7066 ms after Ready. The Windows log on hand predates this timeout. The cause of the missing acknowledgement is still open.

Mac 0.1.16 counts successful cursor placement inside the Mac edge toward the inward requirement. A fresh outward crossing still requires an available connection and no held inputs. The native test failed before the change and passed afterward. All 23 Rust tests, both lint checks, and the signed-for-local-use Mac build passed. The test bundle is `dist/Input Hop 0.1.16.app`. Its executable SHA-256 is b6d74b7eae67644a92d3dc2e24d82c4b90eb09c88aae9e10e45dc98cd24a179a. The test build awaits an installed reconnect check. Release acceptance remains open.

The later Windows log matched this incident. Both apps logged Ready 198–199 ms after disconnect. Windows logged "peer disconnected" and no stale-input or display-edge error at that point. The Mac closed after the acknowledgement deadline. In the preceding five-second sample, 95th-percentile acknowledgement time rose to 144 ms from 24 ms in the previous sample. Later crossings returned to 23–32 ms. The logs cannot distinguish network delay from a stalled input path on either computer. If the timeout recurs, correlate transport timing with Windows receive, injection, and acknowledgement timing before changing the recovery budget.

### SkyCapBench foreground input

Max reported that the packaged Unreal window appeared to hide or capture Input Hop's pointer. The latest Mac log shows sustained acknowledgements and a normal edge return, with recent p95 times of 26–33 ms. The log does not record which Windows app had focus. Compare the behavior with a locally attached Windows mouse while SkyCapBench has focus. If both paths behave the same way, inspect the Unreal viewport capture, lock, and cursor visibility settings. If only forwarded input fails, capture Windows cursor visibility and confinement while the issue occurs. [Unreal viewport input settings](https://dev.epicgames.com/documentation/unreal-engine/input-settings-in-the-unreal-engine-project-settings?lang=en-US)

### December 10 wrap verification

Mac 0.1.17 uses a rabbit icon that follows the menu bar appearance. The installed app passed signature verification and reported Ready after the update. The Mac return after a dropout, SkyCapBench input behavior, and the eight-hour reliability test still need hardware verification.

All 23 Rust tests and the native Mac pointer test passed. Formatting, lint on both targets, and both optimized builds passed.
