// A windowed application with no .app bundle, the shape a development build runs in.
// Built and driven by bare-window.py.
#import <AppKit/AppKit.h>

int main(void) {
  @autoreleasepool {
    NSApplication *app = [NSApplication sharedApplication];
    // Without a bundle there is no Info.plist to ask for this.
    [app setActivationPolicy:NSApplicationActivationPolicyRegular];
    NSWindow *window = [[NSWindow alloc] initWithContentRect:NSMakeRect(20, 20, 240, 80)
                                                   styleMask:NSWindowStyleMaskTitled
                                                     backing:NSBackingStoreBuffered
                                                       defer:NO];
    window.title = @"Axon live bare window";
    // Never activated: the probe needs the window to exist, not to have the desktop's focus.
    [window orderBack:nil];
    // A backstop for a driver that died without cleaning up.
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 120 * NSEC_PER_SEC), dispatch_get_main_queue(),
                   ^{ exit(0); });
    [app run];
  }
}
