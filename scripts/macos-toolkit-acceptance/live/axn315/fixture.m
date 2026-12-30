// Two windows whose values are withheld for what stands above a named group. Built and driven by bench.py.
//
//   window "Recovery code"  > group "First" > group "First codes"  > text
//   window "Axon bench 315" > group "Second", help "Recovery code" > group "Second codes" > text
//                           > group "Cities" > text "Paris", which nothing withholds
//
// With --describe it prints what each group and text answers to Accessibility, and exits.
#import <AppKit/AppKit.h>

static NSView *group(NSString *label, NSString *help, NSView *child, CGFloat x) {
  NSView *view = [[NSView alloc] initWithFrame:NSMakeRect(x, 5, 180, 60)];
  view.accessibilityElement = YES;
  view.accessibilityRole = NSAccessibilityGroupRole;
  view.accessibilityLabel = label;
  view.accessibilityHelp = help;
  [view addSubview:child];
  return view;
}

static NSView *text(NSString *value) {
  NSTextField *field = [NSTextField labelWithString:value];
  field.frame = NSMakeRect(5, 5, 160, 20);
  return field;
}

static NSWindow *window(NSString *title, CGFloat y, NSArray<NSView *> *views) {
  NSWindow *window = [[NSWindow alloc] initWithContentRect:NSMakeRect(20, y, 420, 80)
                                                 styleMask:NSWindowStyleMaskTitled
                                                   backing:NSBackingStoreBuffered
                                                     defer:NO];
  window.title = title;
  for (NSView *view in views) [window.contentView addSubview:view];
  // Never activated: the bench needs the window to exist, not to have the desktop's focus.
  [window orderBack:nil];
  return window;
}

static void describe(id element) {
  id value = [element isKindOfClass:NSTextField.class] ? [element accessibilityValue] : nil;
  if ([element isAccessibilityElement] || value) {
    printf("role=%s title=%s label=%s help=%s value=%s\n", [[element accessibilityRole] UTF8String],
           [[[element accessibilityTitle] debugDescription] UTF8String], [[element accessibilityLabel] UTF8String],
           [[element accessibilityHelp] UTF8String], [[value description] UTF8String]);
  }
  for (NSView *child in [element subviews]) describe(child);
}

int main(int argc, char **argv) {
  @autoreleasepool {
    NSApplication *app = [NSApplication sharedApplication];
    // Without a bundle there is no Info.plist to ask for this.
    [app setActivationPolicy:NSApplicationActivationPolicyRegular];
    NSString *body = @"alpha bravo charlie";
    NSArray<NSWindow *> *windows = @[
      window(@"Recovery code", 20, @[ group(@"First", nil, group(@"First codes", nil, text(body), 0), 5) ]),
      window(@"Axon bench 315", 140, @[
        group(@"Second", @"Recovery code", group(@"Second codes", nil, text(body), 0), 5),
        group(@"Cities", nil, text(@"Paris"), 200)
      ])
    ];
    if (argc > 1 && strcmp(argv[1], "--describe") == 0) {
      for (NSWindow *each in windows) describe(each.contentView);
      return 0;
    }
    // A backstop for a driver that died without cleaning up.
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 120 * NSEC_PER_SEC), dispatch_get_main_queue(),
                   ^{ exit(0); });
    [app run];
  }
}
