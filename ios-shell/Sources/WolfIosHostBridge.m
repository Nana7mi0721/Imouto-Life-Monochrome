#import "WolfIosHostBridge.h"

#import <AVFoundation/AVFoundation.h>
#import <UIKit/UIKit.h>
#import <objc/runtime.h>

#include <limits.h>
#include <math.h>

static int g_lastSafeLeft = -1;
static int g_lastSafeTop = -1;
static int g_lastSafeRight = -1;
static int g_lastSafeBottom = -1;
static BOOL g_winitClassSwizzled = NO;

static int WolfClampedInsetPx(CGFloat points, CGFloat scale) {
    CGFloat physical = points * scale;
    long value = lround(physical);
    if (value < 0) {
        return 0;
    }
    if (value > INT_MAX) {
        return INT_MAX;
    }
    return (int)value;
}

static UIWindow *WolfGameWindow(void) {
    UIApplication *app = UIApplication.sharedApplication;
    UIWindow *firstVisible = nil;
    for (UIScene *scene in app.connectedScenes) {
        if (![scene isKindOfClass:[UIWindowScene class]]) {
            continue;
        }
        for (UIWindow *window in ((UIWindowScene *)scene).windows) {
            if (window.isHidden || window.rootViewController == nil) {
                continue;
            }
            if (firstVisible == nil) {
                firstVisible = window;
            }
            if (window.isKeyWindow) {
                return window;
            }
        }
    }
    if (firstVisible != nil) {
        return firstVisible;
    }
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
    for (UIWindow *window in app.windows) {
        if (!window.isHidden && window.rootViewController != nil) {
            return window;
        }
    }
#pragma clang diagnostic pop
    return nil;
}

static void WolfReportSafeAreaInsets(BOOL force) {
    if (![NSThread isMainThread]) {
        dispatch_async(dispatch_get_main_queue(), ^{
            WolfReportSafeAreaInsets(force);
        });
        return;
    }
    UIWindow *window = WolfGameWindow();
    if (window == nil) {
        return;
    }
    UIEdgeInsets insets = window.safeAreaInsets;
    CGFloat scale = window.contentScaleFactor > 0
        ? window.contentScaleFactor
        : window.screen.scale;
    if (scale <= 0) {
        scale = 1.0;
    }
    int left = WolfClampedInsetPx(insets.left, scale);
    int top = WolfClampedInsetPx(insets.top, scale);
    int right = WolfClampedInsetPx(insets.right, scale);
    int bottom = WolfClampedInsetPx(insets.bottom, scale);
    if (!force
        && left == g_lastSafeLeft
        && top == g_lastSafeTop
        && right == g_lastSafeRight
        && bottom == g_lastSafeBottom) {
        return;
    }
    g_lastSafeLeft = left;
    g_lastSafeTop = top;
    g_lastSafeRight = right;
    g_lastSafeBottom = bottom;
    wolf_ios_set_safe_area_insets(left, top, right, bottom);
}

static BOOL WolfPrefersHiddenImpl(id self, SEL _cmd) {
    (void)self;
    (void)_cmd;
    return YES;
}

static UIRectEdge WolfDeferEdgesImpl(id self, SEL _cmd) {
    (void)self;
    (void)_cmd;
    return UIRectEdgeAll;
}

static void WolfApplyRootControllerAppearanceUpdates(void) {
    UIWindow *window = WolfGameWindow();
    UIViewController *controller = window.rootViewController;
    if (controller == nil) {
        return;
    }
    [controller setNeedsStatusBarAppearanceUpdate];
    [controller setNeedsUpdateOfHomeIndicatorAutoHidden];
    [controller setNeedsUpdateOfScreenEdgesDeferringSystemGestures];
}

static void WolfEnsureWinitControllerSwizzle(void) {
    if (g_winitClassSwizzled) {
        return;
    }
    Class cls = NSClassFromString(@"WinitUIViewController");
    if (cls == Nil) {
        return;
    }
    SEL selectors[3] = {
        @selector(prefersStatusBarHidden),
        @selector(prefersHomeIndicatorAutoHidden),
        @selector(preferredScreenEdgesDeferringSystemGestures),
    };
    IMP replacements[3] = {
        (IMP)WolfPrefersHiddenImpl,
        (IMP)WolfPrefersHiddenImpl,
        (IMP)WolfDeferEdgesImpl,
    };
    const char *fallbackTypes[3] = { "B16@0:8", "B16@0:8", "Q16@0:8" };
    for (NSUInteger index = 0; index < 3; index++) {
        Method existing = class_getInstanceMethod(cls, selectors[index]);
        const char *types = existing ? method_getTypeEncoding(existing) : fallbackTypes[index];
        class_replaceMethod(cls, selectors[index], replacements[index], types);
    }
    g_winitClassSwizzled = YES;
    WolfApplyRootControllerAppearanceUpdates();
}

static void WolfConfigureAudioSession(void) {
    AVAudioSession *session = [AVAudioSession sharedInstance];
    NSError *categoryError = nil;
    [session setCategory:AVAudioSessionCategoryAmbient
                    mode:AVAudioSessionModeDefault
                 options:0
                   error:&categoryError];
    NSError *activeError = nil;
    [session setActive:YES error:&activeError];
}

static void WolfSweepStalePickerTempFiles(void) {
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), ^{
        NSFileManager *manager = [NSFileManager defaultManager];
        NSString *tempDir = NSTemporaryDirectory();
        NSArray<NSString *> *names = [manager contentsOfDirectoryAtPath:tempDir error:nil];
        NSDate *now = [NSDate date];
        NSTimeInterval maxAge = 24.0 * 60.0 * 60.0;
        for (NSString *name in names) {
            if (![name hasPrefix:@"ImoutoLife-import-"] && ![name hasPrefix:@"ImoutoLife-export-"]) {
                continue;
            }
            NSString *fullPath = [tempDir stringByAppendingPathComponent:name];
            NSDictionary<NSFileAttributeKey, id> *attributes =
                [manager attributesOfItemAtPath:fullPath error:nil];
            NSDate *modified = attributes[NSFileModificationDate];
            if (modified != nil && [now timeIntervalSinceDate:modified] > maxAge) {
                [manager removeItemAtPath:fullPath error:nil];
            }
        }
    });
}

@interface UIView (WolfHostBridgeSafeArea)
- (void)wolf_safeAreaInsetsDidChange;
@end

@implementation UIView (WolfHostBridgeSafeArea)

- (void)wolf_safeAreaInsetsDidChange {
    [self wolf_safeAreaInsetsDidChange];
    if ([NSThread isMainThread] && self.window != nil) {
        dispatch_async(dispatch_get_main_queue(), ^{
            WolfReportSafeAreaInsets(NO);
        });
    }
}

@end

@interface UIViewController (WolfHostBridgeAppearance)
- (BOOL)wolf_prefersStatusBarHidden;
- (BOOL)wolf_prefersHomeIndicatorAutoHidden;
- (UIRectEdge)wolf_preferredScreenEdgesDeferringSystemGestures;
@end

@implementation UIViewController (WolfHostBridgeAppearance)

- (BOOL)wolf_prefersStatusBarHidden {
    return YES;
}

- (BOOL)wolf_prefersHomeIndicatorAutoHidden {
    return YES;
}

- (UIRectEdge)wolf_preferredScreenEdgesDeferringSystemGestures {
    return UIRectEdgeAll;
}

@end

@interface WolfIosHostBridge ()
@property(nonatomic, strong) NSTimer *policyTimer;
@end

@implementation WolfIosHostBridge

+ (instancetype)sharedInstance {
    static WolfIosHostBridge *instance = nil;
    static dispatch_once_t onceToken;
    dispatch_once(&onceToken, ^{
        instance = [[WolfIosHostBridge alloc] init];
    });
    return instance;
}

+ (void)load {
    [self prepareHostIntegration];
}

+ (void)prepareHostIntegration {
    static dispatch_once_t onceToken;
    dispatch_once(&onceToken, ^{
        WolfIosHostBridge *bridge = [self sharedInstance];
        NSNotificationCenter *center = [NSNotificationCenter defaultCenter];
        [center addObserver:bridge
                   selector:@selector(wolf_willResignActive:)
                       name:UIApplicationWillResignActiveNotification
                     object:nil];
        [center addObserver:bridge
                   selector:@selector(wolf_didEnterBackground:)
                       name:UIApplicationDidEnterBackgroundNotification
                     object:nil];
        [center addObserver:bridge
                   selector:@selector(wolf_willEnterForeground:)
                       name:UIApplicationWillEnterForegroundNotification
                     object:nil];
        [center addObserver:bridge
                   selector:@selector(wolf_didBecomeActive:)
                       name:UIApplicationDidBecomeActiveNotification
                     object:nil];
        [center addObserver:bridge
                   selector:@selector(wolf_didReceiveMemoryWarning:)
                       name:UIApplicationDidReceiveMemoryWarningNotification
                     object:nil];
        [center addObserver:bridge
                   selector:@selector(wolf_didFinishLaunching:)
                       name:UIApplicationDidFinishLaunchingNotification
                     object:nil];
        [center addObserver:bridge
                   selector:@selector(wolf_orientationDidChange:)
                       name:UIDeviceOrientationDidChangeNotification
                     object:nil];

        Method safeAreaMethod = class_getInstanceMethod(
            [UIView class], @selector(safeAreaInsetsDidChange));
        Method bridgeSafeAreaMethod = class_getInstanceMethod(
            [UIView class], @selector(wolf_safeAreaInsetsDidChange));
        if (safeAreaMethod != NULL && bridgeSafeAreaMethod != NULL) {
            method_exchangeImplementations(safeAreaMethod, bridgeSafeAreaMethod);
        }

        Method hiddenMethod = class_getInstanceMethod(
            [UIViewController class], @selector(prefersStatusBarHidden));
        Method bridgeHiddenMethod = class_getInstanceMethod(
            [UIViewController class], @selector(wolf_prefersStatusBarHidden));
        if (hiddenMethod != NULL && bridgeHiddenMethod != NULL) {
            method_exchangeImplementations(hiddenMethod, bridgeHiddenMethod);
        }

        Method homeMethod = class_getInstanceMethod(
            [UIViewController class], @selector(prefersHomeIndicatorAutoHidden));
        Method bridgeHomeMethod = class_getInstanceMethod(
            [UIViewController class], @selector(wolf_prefersHomeIndicatorAutoHidden));
        if (homeMethod != NULL && bridgeHomeMethod != NULL) {
            method_exchangeImplementations(homeMethod, bridgeHomeMethod);
        }

        Method edgesMethod = class_getInstanceMethod(
            [UIViewController class], @selector(preferredScreenEdgesDeferringSystemGestures));
        Method bridgeEdgesMethod = class_getInstanceMethod(
            [UIViewController class], @selector(wolf_preferredScreenEdgesDeferringSystemGestures));
        if (edgesMethod != NULL && bridgeEdgesMethod != NULL) {
            method_exchangeImplementations(edgesMethod, bridgeEdgesMethod);
        }
    });
}

- (void)ensurePolicyTimer {
    if (self.policyTimer != nil) {
        return;
    }
    NSTimer *timer = [NSTimer timerWithTimeInterval:0.5
                                            repeats:YES
                                              block:^(NSTimer *_) {
        UIApplication *app = UIApplication.sharedApplication;
        app.idleTimerDisabled = YES;
        WolfEnsureWinitControllerSwizzle();
        WolfReportSafeAreaInsets(NO);
    }];
    [NSRunLoop.mainRunLoop addTimer:timer forMode:NSRunLoopCommonModes];
    self.policyTimer = timer;
}

- (void)wolf_didFinishLaunching:(NSNotification *)note {
    (void)note;
    UIApplication *app = UIApplication.sharedApplication;
    app.idleTimerDisabled = YES;
    WolfConfigureAudioSession();

    NSNotificationCenter *center = [NSNotificationCenter defaultCenter];
    [center addObserver:self
               selector:@selector(wolf_audioInterruption:)
                   name:AVAudioSessionInterruptionNotification
                 object:nil];
    [center addObserver:self
               selector:@selector(wolf_audioRouteChange:)
                   name:AVAudioSessionRouteChangeNotification
                 object:nil];
    [center addObserver:self
               selector:@selector(wolf_audioMediaServicesReset:)
                   name:AVAudioSessionMediaServicesWereResetNotification
                 object:nil];

    WolfSweepStalePickerTempFiles();
    WolfReportSafeAreaInsets(YES);
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(0.2 * NSEC_PER_SEC)),
                   dispatch_get_main_queue(), ^{
        WolfReportSafeAreaInsets(NO);
    });
    [self ensurePolicyTimer];
}

- (void)wolf_willResignActive:(NSNotification *)note {
    (void)note;
    wolf_ios_notify_lifecycle(0);
}

- (void)wolf_didEnterBackground:(NSNotification *)note {
    (void)note;
    wolf_ios_notify_lifecycle(1);
}

- (void)wolf_willEnterForeground:(NSNotification *)note {
    (void)note;
    wolf_ios_notify_lifecycle(2);
}

- (void)wolf_didBecomeActive:(NSNotification *)note {
    (void)note;
    wolf_ios_notify_lifecycle(3);
    UIApplication.sharedApplication.idleTimerDisabled = YES;
    WolfConfigureAudioSession();
    WolfEnsureWinitControllerSwizzle();
    WolfApplyRootControllerAppearanceUpdates();
    WolfReportSafeAreaInsets(YES);
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(0.3 * NSEC_PER_SEC)),
                   dispatch_get_main_queue(), ^{
        WolfReportSafeAreaInsets(NO);
    });
    [self ensurePolicyTimer];
}

- (void)wolf_didReceiveMemoryWarning:(NSNotification *)note {
    (void)note;
    wolf_ios_notify_lifecycle(4);
}

- (void)wolf_orientationDidChange:(NSNotification *)note {
    (void)note;
    dispatch_async(dispatch_get_main_queue(), ^{
        WolfReportSafeAreaInsets(NO);
    });
}

- (void)wolf_audioInterruption:(NSNotification *)note {
    if (![NSThread isMainThread]) {
        dispatch_async(dispatch_get_main_queue(), ^{
            [self wolf_audioInterruption:note];
        });
        return;
    }
    NSNumber *typeValue = note.userInfo[AVAudioSessionInterruptionTypeKey];
    NSUInteger type = typeValue.unsignedIntegerValue;
    if (type == AVAudioSessionInterruptionTypeBegan) {
        wolf_ios_notify_audio_interruption(true, false);
        return;
    }
    NSNumber *optionValue = note.userInfo[AVAudioSessionInterruptionOptionKey];
    AVAudioSessionInterruptionOptions options =
        (AVAudioSessionInterruptionOptions)optionValue.unsignedIntegerValue;
    BOOL shouldResume = (options & AVAudioSessionInterruptionOptionShouldResume) != 0;
    [[AVAudioSession sharedInstance] setActive:YES error:nil];
    wolf_ios_notify_audio_interruption(false, shouldResume ? true : false);
}

- (void)wolf_audioRouteChange:(NSNotification *)note {
    NSNumber *reasonValue = note.userInfo[AVAudioSessionRouteChangeReasonKey];
    AVAudioSessionRouteChangeReason reason =
        (AVAudioSessionRouteChangeReason)reasonValue.unsignedIntegerValue;
    if (reason == AVAudioSessionRouteChangeReasonOldDeviceUnavailable) {
        wolf_ios_notify_audio_route_lost();
    }
}

- (void)wolf_audioMediaServicesReset:(NSNotification *)note {
    (void)note;
    WolfConfigureAudioSession();
    wolf_ios_notify_audio_route_lost();
}

@end
