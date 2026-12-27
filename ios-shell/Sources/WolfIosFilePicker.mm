#import <Foundation/Foundation.h>
#import <UIKit/UIKit.h>
#import <UniformTypeIdentifiers/UniformTypeIdentifiers.h>

#include <fcntl.h>
#include <stdint.h>
#include <sys/stat.h>
#include <unistd.h>

#include <atomic>

#import "WolfIosHostBridge.h"

typedef NS_ENUM(NSInteger, WolfFilePickerMode) {
    WolfFilePickerModeImport = 0,
    WolfFilePickerModeExport = 1,
};

@protocol WolfFilePickerWindowDelegate <NSObject>
@property(nonatomic, readonly, strong) UIWindow *window;
@end

@interface WolfFilePickerDelegate : NSObject <UIDocumentPickerDelegate,
        UIAdaptivePresentationControllerDelegate>
@property(nonatomic, assign) WolfFilePickerMode mode;
@property(nonatomic, assign) uint64_t requestId;
@property(nonatomic, copy) NSString *exportTempDir;
@property(nonatomic, weak) UIViewController *presentedPicker;
- (void)finishWithStatus:(int)status path:(NSString *)path;
@end

static WolfFilePickerDelegate *g_activePicker = nil;

// Monotonic request ids issued by Rust; cancellation raises the minimum valid
// floor so already-queued main-queue presentation blocks cannot present stale UI.
static std::atomic<uint64_t> g_latestRequestId(0);
static std::atomic<uint64_t> g_minValidRequestId(0);

static void WolfNoteIssuedRequest(uint64_t request_id) {
    uint64_t current = g_latestRequestId.load(std::memory_order_relaxed);
    while (current < request_id
            && !g_latestRequestId.compare_exchange_weak(current, request_id,
                    std::memory_order_relaxed, std::memory_order_relaxed)) {
    }
}

static BOOL WolfRequestIsCurrent(uint64_t request_id) {
    return request_id >= g_minValidRequestId.load(std::memory_order_acquire);
}

static void WolfInvalidateIssuedRequests(void) {
    uint64_t latest = g_latestRequestId.load(std::memory_order_relaxed);
    uint64_t next = latest == UINT64_MAX ? latest : latest + 1;
    uint64_t current = g_minValidRequestId.load(std::memory_order_relaxed);
    while (current < next
            && !g_minValidRequestId.compare_exchange_weak(current, next,
                    std::memory_order_acq_rel, std::memory_order_relaxed)) {
    }
}

static UIWindow *WolfKeyWindowFallback(void) {
    for (UIScene *scene in UIApplication.sharedApplication.connectedScenes) {
        if (![scene isKindOfClass:[UIWindowScene class]]) {
            continue;
        }
        for (UIWindow *candidate in ((UIWindowScene *)scene).windows) {
            if (candidate.isKeyWindow && !candidate.isHidden) {
                return candidate;
            }
        }
    }
    return nil;
}

static UIViewController *WolfRootViewController(void) {
    UIWindow *window = nil;
    id delegate = UIApplication.sharedApplication.delegate;
    if (delegate && [delegate respondsToSelector:@selector(window)]) {
        window = [(id<WolfFilePickerWindowDelegate>)delegate window];
    }
    if (!window) {
        window = WolfKeyWindowFallback();
    }
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
    if (!window) {
        for (UIWindow *candidate in UIApplication.sharedApplication.windows) {
            if (!candidate.isHidden && candidate.rootViewController != nil) {
                window = candidate;
                break;
            }
        }
    }
    if (!window) {
        window = UIApplication.sharedApplication.keyWindow;
    }
#pragma clang diagnostic pop
    UIViewController *controller = window.rootViewController;
    while (controller.presentedViewController) {
        controller = controller.presentedViewController;
    }
    return controller;
}

static NSError *WolfPickerError(NSString *message) {
    return [NSError errorWithDomain:@"ImoutoLifeFilePicker"
        code:1
        userInfo:@{ NSLocalizedDescriptionKey: message }];
}

static const unsigned long long kWolfMaxImportFileBytes = 64ULL * 1024ULL * 1024ULL;
static const NSUInteger kWolfImportChunkBytes = 256 * 1024;

static dispatch_queue_t WolfImportQueue(void) {
    static dispatch_queue_t queue = nil;
    static dispatch_once_t onceToken;
    dispatch_once(&onceToken, ^{
        queue = dispatch_queue_create("com.imoutolife.file-import", DISPATCH_QUEUE_SERIAL);
    });
    return queue;
}

// Takes ownership of closing `input`; enforces the byte cap during streaming.
static BOOL WolfStreamCopyHandle(NSFileHandle *input,
        NSString *destination,
        NSString *readErrorMessage,
        NSString *writeErrorMessage,
        NSString *sizeLimitMessage,
        NSError **error) {
    NSFileManager *manager = [NSFileManager defaultManager];
    if (![manager createFileAtPath:destination contents:nil attributes:nil]) {
        [input closeFile];
        if (error) {
            *error = WolfPickerError(writeErrorMessage);
        }
        return NO;
    }
    NSError *openError = nil;
    NSFileHandle *output = [NSFileHandle fileHandleForWritingToURL:[NSURL fileURLWithPath:destination]
            error:&openError];
    if (!output) {
        [input closeFile];
        [manager removeItemAtPath:destination error:nil];
        if (error) {
            *error = openError ?: WolfPickerError(writeErrorMessage);
        }
        return NO;
    }
    BOOL ok = YES;
    unsigned long long total = 0;
    while (ok) {
        @autoreleasepool {
            NSError *readError = nil;
            NSData *chunk = [input readDataUpToLength:kWolfImportChunkBytes error:&readError];
            if (!chunk) {
                ok = NO;
                if (error) {
                    *error = readError ?: WolfPickerError(readErrorMessage);
                }
                break;
            }
            if (chunk.length == 0) {
                break;
            }
            total += (unsigned long long)chunk.length;
            if (total > kWolfMaxImportFileBytes) {
                ok = NO;
                if (error) {
                    *error = WolfPickerError(sizeLimitMessage);
                }
                break;
            }
            NSError *writeError = nil;
            if (![output writeData:chunk error:&writeError]) {
                ok = NO;
                if (error) {
                    *error = writeError ?: WolfPickerError(writeErrorMessage);
                }
                break;
            }
        }
    }
    if (ok) {
        NSError *closeError = nil;
        ok = [output closeAndReturnError:&closeError];
        if (!ok && error) {
            *error = closeError ?: WolfPickerError(writeErrorMessage);
        }
    } else {
        [output closeFile];
    }
    [input closeFile];
    if (!ok) {
        [manager removeItemAtPath:destination error:nil];
    }
    return ok;
}

static BOOL WolfStreamCopyFile(NSURL *source, NSString *destination, NSError **error) {
    NSError *openError = nil;
    NSFileHandle *input = [NSFileHandle fileHandleForReadingFromURL:source error:&openError];
    if (!input) {
        if (error) {
            *error = openError ?: WolfPickerError(@"无法读取所选文件。");
        }
        return NO;
    }
    return WolfStreamCopyHandle(input,
            destination,
            @"无法读取所选文件。",
            @"无法写入导入临时文件。",
            @"所选文件超过 64 MiB 上限，无法导入。",
            error);
}

static NSString *WolfCopyIntoAppTemp(NSURL *source, NSError **error) {
    BOOL scoped = [source startAccessingSecurityScopedResource];
    NSNumber *isDirectory = nil;
    [source getResourceValue:&isDirectory forKey:NSURLIsDirectoryKey error:NULL];
    if (isDirectory.boolValue) {
        if (scoped) {
            [source stopAccessingSecurityScopedResource];
        }
        if (error) {
            *error = WolfPickerError(@"请选择存档文件，而不是文件夹。");
        }
        return nil;
    }
    NSNumber *fileSize = nil;
    [source getResourceValue:&fileSize forKey:NSURLFileSizeKey error:NULL];
    if (fileSize && fileSize.unsignedLongLongValue > kWolfMaxImportFileBytes) {
        if (scoped) {
            [source stopAccessingSecurityScopedResource];
        }
        if (error) {
            *error = WolfPickerError(@"所选文件超过 64 MiB 上限，无法导入。");
        }
        return nil;
    }
    NSString *name = source.lastPathComponent.length ? source.lastPathComponent : @"import.sav";
    NSString *destination = [NSTemporaryDirectory() stringByAppendingPathComponent:
            [NSString stringWithFormat:@"ImoutoLife-import-%@-%@", NSUUID.UUID.UUIDString, name]];

    __block NSError *copyError = nil;
    __block BOOL copied = NO;
    NSFileCoordinator *coordinator = [[NSFileCoordinator alloc] initWithFilePresenter:nil];
    NSError *coordinationError = nil;
    [coordinator coordinateReadingItemAtURL:source
            options:NSFileCoordinatorReadingWithoutChanges
            error:&coordinationError
            byAccessor:^(NSURL *coordinatedURL) {
        copied = WolfStreamCopyFile(coordinatedURL, destination, &copyError);
    }];
    if (!copied) {
        [[NSFileManager defaultManager] removeItemAtPath:destination error:nil];
        if (error) {
            *error = copyError ?: coordinationError ?: WolfPickerError(@"无法读取所选文件。");
        }
    }
    if (scoped) {
        [source stopAccessingSecurityScopedResource];
    }
    return copied ? destination : nil;
}

static void WolfReportError(uint64_t request_id, NSString *message) {
    const char *text = message.length ? message.UTF8String : "iOS 文件选择器不可用。";
    wolf_ios_picker_result(request_id, text ? text : "", 2);
}

static void WolfReportErrorAsync(uint64_t request_id, NSString *message) {
    NSString *copy = [message copy];
    dispatch_async(dispatch_get_main_queue(), ^{
        if (WolfRequestIsCurrent(request_id)) {
            WolfReportError(request_id, copy);
        }
    });
}

static BOOL WolfCanPresentFromController(UIViewController *root) {
    return root != nil
        && root.view.window != nil
        && !root.isBeingDismissed
        && root.presentedViewController == nil;
}

static void WolfSchedulePresentationWatchdog(WolfFilePickerDelegate *delegate,
        UIViewController *root,
        UIDocumentPickerViewController *picker) {
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(1.0 * NSEC_PER_SEC)),
            dispatch_get_main_queue(), ^{
        if (g_activePicker == delegate
                && picker.presentingViewController == nil
                && root.presentedViewController != picker) {
            [delegate finishWithStatus:2 path:@"无法显示文件选择器，请稍后重试。"];
        }
    });
}

@implementation WolfFilePickerDelegate

- (void)finishWithStatus:(int)status path:(NSString *)path {
    if (g_activePicker != self || !WolfRequestIsCurrent(self.requestId)) {
        return;
    }
    g_activePicker = nil;
    self.presentedPicker = nil;
    if (self.exportTempDir.length) {
        [[NSFileManager defaultManager] removeItemAtPath:self.exportTempDir error:nil];
        self.exportTempDir = nil;
    }
    const char *text = path.length ? path.UTF8String : "";
    wolf_ios_picker_result(self.requestId, text ? text : "", status);
}

- (void)documentPickerWasCancelled:(UIDocumentPickerViewController *)controller {
    (void)controller;
    [self finishWithStatus:1 path:nil];
}

- (void)presentationControllerDidDismiss:(UIPresentationController *)presentationController {
    (void)presentationController;
    [self finishWithStatus:1 path:nil];
}

- (void)documentPicker:(UIDocumentPickerViewController *)controller
        didPickDocumentsAtURLs:(NSArray<NSURL *> *)urls {
    (void)controller;
    NSURL *url = urls.firstObject;
    if (url == nil) {
        NSString *message = self.mode == WolfFilePickerModeExport
                ? @"没有选择导出位置。"
                : @"没有选择存档文件。";
        [self finishWithStatus:2 path:message];
        return;
    }
    if (self.mode == WolfFilePickerModeExport) {
        [self finishWithStatus:0 path:url.path];
        return;
    }

    NSURL *source = url;
    uint64_t requestId = self.requestId;
    dispatch_async(WolfImportQueue(), ^{
        NSError *error = nil;
        NSString *copied = WolfCopyIntoAppTemp(source, &error);
        NSString *message = copied ? nil : (error.localizedDescription ?: @"无法读取所选文件。");
        dispatch_async(dispatch_get_main_queue(), ^{
            if (g_activePicker != self || !WolfRequestIsCurrent(requestId)) {
                if (copied) {
                    [[NSFileManager defaultManager] removeItemAtPath:copied error:nil];
                }
                return;
            }
            if (!copied) {
                [self finishWithStatus:2 path:message];
                return;
            }
            [self finishWithStatus:0 path:copied];
        });
    });
}

- (void)documentPicker:(UIDocumentPickerViewController *)controller
        didPickDocumentAtURL:(NSURL *)url {
    (void)controller;
    if (url == nil) {
        [self finishWithStatus:2 path:@"没有选择存档文件。"];
        return;
    }
    [self documentPicker:controller didPickDocumentsAtURLs:@[url]];
}

@end

extern "C" void wolf_ios_present_import_picker(uint64_t request_id) {
    WolfNoteIssuedRequest(request_id);
    dispatch_async(dispatch_get_main_queue(), ^{
        if (!WolfRequestIsCurrent(request_id)) {
            return;
        }
        if (g_activePicker) {
            WolfReportError(request_id, @"文件选择器已经在打开。");
            return;
        }
        UIViewController *root = WolfRootViewController();
        if (!WolfCanPresentFromController(root)) {
            WolfReportError(request_id, @"无法获取可呈现的 iOS 视图控制器。");
            return;
        }

        WolfFilePickerDelegate *delegate = [WolfFilePickerDelegate new];
        delegate.mode = WolfFilePickerModeImport;
        delegate.requestId = request_id;

        UIDocumentPickerViewController *picker = [[UIDocumentPickerViewController alloc]
            initForOpeningContentTypes:@[ UTTypeData ] asCopy:NO];
        picker.delegate = delegate;
        picker.allowsMultipleSelection = NO;
        picker.modalPresentationStyle = UIModalPresentationFormSheet;
        picker.presentationController.delegate = delegate;
        delegate.presentedPicker = picker;

        g_activePicker = delegate;
        [root presentViewController:picker animated:YES completion:^{
            picker.presentationController.delegate = delegate;
        }];
        WolfSchedulePresentationWatchdog(delegate, root, picker);
    });
}

extern "C" void wolf_ios_present_export_picker(const char *source_path,
        const char *suggested_name,
        uint64_t request_id) {
    NSString *source = source_path
            ? [[NSString stringWithUTF8String:source_path] copy]
            : nil;
    NSString *name = suggested_name
            ? [[NSString stringWithUTF8String:suggested_name] copy]
            : nil;
    WolfNoteIssuedRequest(request_id);

    dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
        if (!WolfRequestIsCurrent(request_id)) {
            return;
        }
        if (!source.length) {
            WolfReportErrorAsync(request_id, @"找不到待导出的存档备份。");
            return;
        }
        int sourceFd = open(source.fileSystemRepresentation, O_RDONLY | O_NOFOLLOW | O_CLOEXEC);
        if (sourceFd < 0) {
            WolfReportErrorAsync(request_id, @"找不到待导出的存档备份。");
            return;
        }
        struct stat sourceStat;
        if (fstat(sourceFd, &sourceStat) != 0 || !S_ISREG(sourceStat.st_mode)) {
            close(sourceFd);
            WolfReportErrorAsync(request_id, @"待导出的路径不是普通文件。");
            return;
        }
        if (sourceStat.st_size < 0
                || (unsigned long long)sourceStat.st_size > kWolfMaxImportFileBytes) {
            close(sourceFd);
            WolfReportErrorAsync(request_id, @"待导出的存档备份超过 64 MiB 上限。");
            return;
        }
        NSString *fileName = name.length
                ? [name componentsSeparatedByString:@"\\"].lastObject.lastPathComponent
                : nil;
        if (!fileName.length || [fileName isEqualToString:@"."]
                || [fileName isEqualToString:@".."]) {
            fileName = @"ImoutoLife-saves.zip";
        }
        if (![fileName.lowercaseString hasSuffix:@".zip"]) {
            fileName = [fileName stringByAppendingString:@".zip"];
        }
        NSString *tempDir = [NSTemporaryDirectory() stringByAppendingPathComponent:
                [NSString stringWithFormat:@"ImoutoLife-export-%@", NSUUID.UUID.UUIDString]];
        NSError *error = nil;
        if (![[NSFileManager defaultManager] createDirectoryAtPath:tempDir
                withIntermediateDirectories:YES
                attributes:nil
                error:&error]) {
            close(sourceFd);
            WolfReportErrorAsync(
                    request_id,
                    error.localizedDescription ?: @"无法创建导出临时目录。");
            return;
        }
        NSFileHandle *input = [[NSFileHandle alloc] initWithFileDescriptor:sourceFd
                closeOnDealloc:YES];
        if (!input) {
            close(sourceFd);
            [[NSFileManager defaultManager] removeItemAtPath:tempDir error:nil];
            WolfReportErrorAsync(request_id, @"无法读取待导出的存档备份。");
            return;
        }
        NSString *destination = [tempDir stringByAppendingPathComponent:fileName];
        if (!WolfStreamCopyHandle(input,
                destination,
                @"无法读取待导出的存档备份。",
                @"无法准备导出文件。",
                @"待导出的存档备份超过 64 MiB 上限。",
                &error)) {
            [[NSFileManager defaultManager] removeItemAtPath:tempDir error:nil];
            WolfReportErrorAsync(
                    request_id,
                    error.localizedDescription ?: @"无法准备导出文件。");
            return;
        }

        if (!WolfRequestIsCurrent(request_id)) {
            [[NSFileManager defaultManager] removeItemAtPath:tempDir error:nil];
            return;
        }

        dispatch_async(dispatch_get_main_queue(), ^{
            if (!WolfRequestIsCurrent(request_id)) {
                [[NSFileManager defaultManager] removeItemAtPath:tempDir error:nil];
                return;
            }
            if (g_activePicker) {
                [[NSFileManager defaultManager] removeItemAtPath:tempDir error:nil];
                WolfReportError(request_id, @"文件选择器已经在打开。");
                return;
            }
            UIViewController *root = WolfRootViewController();
            if (!WolfCanPresentFromController(root)) {
                [[NSFileManager defaultManager] removeItemAtPath:tempDir error:nil];
                WolfReportError(request_id, @"无法获取可呈现的 iOS 视图控制器。");
                return;
            }

            WolfFilePickerDelegate *delegate = [WolfFilePickerDelegate new];
            delegate.mode = WolfFilePickerModeExport;
            delegate.requestId = request_id;
            delegate.exportTempDir = tempDir;

            NSURL *exportURL = [NSURL fileURLWithPath:destination];
            UIDocumentPickerViewController *picker = [[UIDocumentPickerViewController alloc]
                initForExportingURLs:@[ exportURL ]];
            picker.delegate = delegate;
            picker.modalPresentationStyle = UIModalPresentationFormSheet;
            picker.presentationController.delegate = delegate;
            delegate.presentedPicker = picker;

            g_activePicker = delegate;
            [root presentViewController:picker animated:YES completion:^{
                picker.presentationController.delegate = delegate;
            }];
            WolfSchedulePresentationWatchdog(delegate, root, picker);
        });
    });
}

extern "C" void wolf_ios_cancel_picker(void) {
    WolfInvalidateIssuedRequests();
    void (^cancelBlock)(void) = ^{
        WolfFilePickerDelegate *delegate = g_activePicker;
        if (!delegate) {
            return;
        }
        g_activePicker = nil;
        UIViewController *picker = delegate.presentedPicker;
        delegate.presentedPicker = nil;
        if (picker && picker.presentingViewController) {
            [picker dismissViewControllerAnimated:NO completion:nil];
        }
        if (delegate.exportTempDir.length) {
            [[NSFileManager defaultManager] removeItemAtPath:delegate.exportTempDir error:nil];
            delegate.exportTempDir = nil;
        }
    };
    if ([NSThread isMainThread]) {
        cancelBlock();
    } else {
        dispatch_async(dispatch_get_main_queue(), cancelBlock);
    }
}
