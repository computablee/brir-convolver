// Loaded into the apps by compare.sh (DYLD_INSERT_LIBRARIES) to put their windows in the state to measure, the same way
// for every version: WINDOWS=closed, main, or analysis (the Swift version has a separate window for that).
#import <AppKit/AppKit.h>

static void after(double seconds, dispatch_block_t f) {
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(seconds * NSEC_PER_SEC)), dispatch_get_main_queue(), f);
}
static NSArray<NSWindow *> *windows(void) {
    return [NSApp.windows filteredArrayUsingPredicate:[NSPredicate predicateWithBlock:^BOOL(NSWindow *w, id _) {
        return (w.styleMask & NSWindowStyleMaskClosable) && w.visible;
    }]];
}

__attribute__((constructor)) static void start(void) {
    NSString *state = NSProcessInfo.processInfo.environment[@"WINDOWS"];
    after(2, ^{
        if ([state isEqual:@"closed"])
            for (NSWindow *w in windows()) [w performClose:nil];
        if ([state isEqual:@"analysis"])
            for (NSMenuItem *menu in NSApp.mainMenu.itemArray)
                for (NSMenuItem *i in menu.submenu.itemArray)
                    if ([i.title isEqual:@"BRIR Analysis"]) [NSApp sendAction:i.action to:i.target from:i];
    });
    // Hidden windows cost less in some versions and not in others, so nothing may cover them.
    after(3, ^{
        // The smallest last, so that it is in front of the larger ones.
        NSArray *bySize = [windows() sortedArrayUsingComparator:^(NSWindow *a, NSWindow *b) {
            return [@(b.frame.size.width * b.frame.size.height) compare:@(a.frame.size.width * a.frame.size.height)];
        }];
        for (NSWindow *w in bySize) {
            w.level = NSFloatingWindowLevel;
            [w orderFrontRegardless];
        }
    });
    after(5, ^{
        NSMutableArray *seen = [NSMutableArray new];
        for (NSWindow *w in windows())
            [seen addObject:[NSString stringWithFormat:@"%@%@", w.title,
                             w.occlusionState & NSWindowOcclusionStateVisible ? @"" : @" (covered)"]];
        fprintf(stderr, "windows: %s\n", [seen componentsJoinedByString:@", "].UTF8String);
    });
}
