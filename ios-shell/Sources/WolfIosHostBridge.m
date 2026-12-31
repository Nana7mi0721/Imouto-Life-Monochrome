#import "WolfIosHostBridge.h"

#import <AVFoundation/AVFoundation.h>
#import <UIKit/UIKit.h>
#import <objc/runtime.h>

#include <limits.h>
#include <math.h>
#include <sys/stat.h>
#include <unistd.h>

static int g_lastSafeLeft = -1;
static int g_lastSafeTop = -1;
static int g_lastSafeRight = -1;
static int g_lastSafeBottom = -1;
static BOOL g_winitClassSwizzled = NO;
static BOOL g_audioSessionNeedsRetry = NO;
static const NSUInteger kWolfPolicyTimerMaxRetries = 20;

void wolf_ios_show_startup_error(void *view, const char *message) {
    if (!view || !message) {
        return;
    }
    UIView *parent = (__bridge UIView *)view;
    parent.backgroundColor = UIColor.systemBackgroundColor;
    UILabel *label = [[UILabel alloc] init];
    label.translatesAutoresizingMaskIntoConstraints = NO;
    label.text = [NSString stringWithUTF8String:message];
    label.textColor = UIColor.labelColor;
    label.font = [UIFont preferredFontForTextStyle:UIFontTextStyleHeadline];
    label.textAlignment = NSTextAlignmentCenter;
    label.numberOfLines = 0;
    label.adjustsFontSizeToFitWidth = YES;
    label.minimumScaleFactor = 0.6;
    [parent addSubview:label];
    UILayoutGuide *safe = parent.safeAreaLayoutGuide;
    [NSLayoutConstraint activateConstraints:@[
        [label.leadingAnchor constraintEqualToAnchor:safe.leadingAnchor constant:20],
        [label.trailingAnchor constraintEqualToAnchor:safe.trailingAnchor constant:-20],
        [label.topAnchor constraintEqualToAnchor:safe.topAnchor],
        [label.bottomAnchor constraintEqualToAnchor:safe.bottomAnchor],
    ]];
}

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
    CGFloat scale = window.screen.scale > 0
        ? window.screen.scale
        : window.contentScaleFactor;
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
    UIWindow *window = WolfGameWindow();
    Class cls = window.rootViewController.class;
    if (cls == Nil) {
        cls = NSClassFromString(@"WinitUIViewController");
    }
    // Never swizzle the base UIViewController class; that would leak into system pickers.
    if (cls == Nil || cls == [UIViewController class]) {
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
    BOOL categoryOk = [session setCategory:AVAudioSessionCategoryAmbient
                                      mode:AVAudioSessionModeDefault
                                   options:0
                                     error:&categoryError];
    if (!categoryOk) {
        NSLog(@"[WolfIosHostBridge] Failed to set AVAudioSessionCategoryAmbient: %@",
              categoryError ?: @"unknown error");
    }
    NSError *activeError = nil;
    BOOL activeOk = [session setActive:YES error:&activeError];
    if (!activeOk) {
        NSLog(@"[WolfIosHostBridge] Failed to activate AVAudioSession: %@",
              activeError ?: @"unknown error");
    }
    g_audioSessionNeedsRetry = !(categoryOk && activeOk);
}

static BOOL WolfIsRegularNonSymlinkFile(NSString *path) {
    if (path.length == 0) {
        return NO;
    }
    const char *fsPath = path.fileSystemRepresentation;
    if (fsPath == NULL) {
        return NO;
    }
    struct stat lst;
    if (lstat(fsPath, &lst) != 0 || S_ISLNK(lst.st_mode) || !S_ISREG(lst.st_mode)) {
        return NO;
    }
    NSError *attrError = nil;
    NSDictionary<NSFileAttributeKey, id> *attributes =
        [[NSFileManager defaultManager] attributesOfItemAtPath:path error:&attrError];
    if (attributes == nil || attrError != nil) {
        return NO;
    }
    NSString *fileType = attributes[NSFileAttributeType];
    if (![fileType isKindOfClass:[NSString class]]
            || ![fileType isEqualToString:NSFileTypeRegular]) {
        return NO;
    }
    NSNumber *isSymlink = nil;
    BOOL gotLinkValue = [[NSURL fileURLWithPath:path]
        getResourceValue:&isSymlink
        forKey:NSURLIsSymbolicLinkKey
        error:nil];
    if (gotLinkValue && isSymlink.boolValue) {
        return NO;
    }
    return YES;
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
            if (!WolfIsRegularNonSymlinkFile(fullPath)) {
                continue;
            }
            NSDictionary<NSFileAttributeKey, id> *attributes =
                [manager attributesOfItemAtPath:fullPath error:nil];
            NSDate *modified = attributes[NSFileModificationDate];
            if (modified != nil && [now timeIntervalSinceDate:modified] > maxAge) {
                if (WolfIsRegularNonSymlinkFile(fullPath)) {
                    const char *fsPath = fullPath.fileSystemRepresentation;
                    if (fsPath != NULL) {
                        unlink(fsPath);
                    }
                }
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
    if ([NSThread isMainThread] && self.window != nil && self == self.window) {
        dispatch_async(dispatch_get_main_queue(), ^{
            WolfReportSafeAreaInsets(NO);
        });
    }
}

@end

// Only the game view controller's chrome is overridden; swizzling UIViewController
// itself would leak hidden status bar and deferred edges into UIDocumentPickerViewController.
static BOOL WolfHostPolicyReady(void) {
    return g_winitClassSwizzled && WolfGameWindow() != nil;
}

@interface WolfIosHostBridge ()
@property(nonatomic, strong) NSTimer *policyTimer;
@property(nonatomic, assign) NSUInteger policyTimerRetries;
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

// Invoked explicitly from main() before wolf_shell_ios_main(); must not touch
// UIApplication.sharedApplication or AVAudioSession before UIApplicationMain runs.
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
    });
}

- (void)stopPolicyTimer {
    [self.policyTimer invalidate];
    self.policyTimer = nil;
    self.policyTimerRetries = 0;
}

- (void)ensurePolicyTimer {
    if (self.policyTimer != nil || WolfHostPolicyReady()) {
        return;
    }
    self.policyTimerRetries = 0;
    __weak typeof(self) weakSelf = self;
    NSTimer *timer = [NSTimer timerWithTimeInterval:0.5
                                            repeats:YES
                                              block:^(NSTimer *unusedTimer) {
        (void)unusedTimer;
        __strong typeof(weakSelf) strongSelf = weakSelf;
        if (strongSelf == nil) {
            return;
        }
        UIApplication.sharedApplication.idleTimerDisabled = YES;
        WolfEnsureWinitControllerSwizzle();
        WolfReportSafeAreaInsets(NO);
        if (WolfHostPolicyReady()) {
            [strongSelf stopPolicyTimer];
            return;
        }
        strongSelf.policyTimerRetries += 1;
        if (strongSelf.policyTimerRetries >= kWolfPolicyTimerMaxRetries) {
            NSLog(@"[WolfIosHostBridge] Policy timer exceeded %lu retries; stopping.",
                  (unsigned long)kWolfPolicyTimerMaxRetries);
            [strongSelf stopPolicyTimer];
        }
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
    [self stopPolicyTimer];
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
    if (g_audioSessionNeedsRetry) {
        NSLog(@"[WolfIosHostBridge] Retrying AVAudioSession configuration on activation.");
    }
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
    if (shouldResume) {
        NSError *activeError = nil;
        BOOL activeOk = [[AVAudioSession sharedInstance] setActive:YES error:&activeError];
        if (!activeOk) {
            g_audioSessionNeedsRetry = YES;
            NSLog(@"[WolfIosHostBridge] Failed to reactivate AVAudioSession after interruption: %@",
                  activeError ?: @"unknown error");
        }
    }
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
    if (![NSThread isMainThread]) {
        dispatch_async(dispatch_get_main_queue(), ^{
            WolfConfigureAudioSession();
            wolf_ios_notify_audio_route_lost();
        });
        return;
    }
    WolfConfigureAudioSession();
    wolf_ios_notify_audio_route_lost();
}

@end
