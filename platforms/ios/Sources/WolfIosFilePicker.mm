#import <Foundation/Foundation.h>
#import <UIKit/UIKit.h>
#import <UniformTypeIdentifiers/UniformTypeIdentifiers.h>

#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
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
@property(nonatomic, assign) BOOL presentationCompleted;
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
    UIWindow *firstVisible = nil;
    for (UIScene *scene in UIApplication.sharedApplication.connectedScenes) {
        if (![scene isKindOfClass:[UIWindowScene class]]) {
            continue;
        }
        for (UIWindow *candidate in ((UIWindowScene *)scene).windows) {
            if (candidate.isHidden || candidate.rootViewController == nil) {
                continue;
            }
            if (firstVisible == nil) {
                firstVisible = candidate;
            }
            if (candidate.isKeyWindow) {
                return candidate;
            }
        }
    }
    return firstVisible;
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

// Picker callback statuses mirror mobile_host.rs (0 OK, 1 cancelled, 2 generic error).
// Rust maps any status other than 0/1 to failure and surfaces `path` as the error text,
// so distinct non-0/1 statuses stay ABI-compatible without changing extern signatures.
static const int kWolfPickerStatusError = 2;
static const int kWolfPickerStatusInvalidUtf8Path = 3;
static const int kWolfPickerStatusExportSourceMissing = 4;

static const NSInteger kWolfPickerErrorGeneric = 1;
static const NSInteger kWolfPickerErrorInvalidUtf8Path = 1003;
static const NSInteger kWolfPickerErrorExportSourceMissing = 1004;

static NSError *WolfPickerErrorWithCode(NSString *message, NSInteger code) {
    return [NSError errorWithDomain:@"ImoutoLifeFilePicker"
        code:code
        userInfo:@{ NSLocalizedDescriptionKey: message }];
}

static NSError *WolfPickerError(NSString *message) {
    return WolfPickerErrorWithCode(message, kWolfPickerErrorGeneric);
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

// Borrows `srcFd` (caller closes it); owns `dstFd` and removes partial destination on failure.
static BOOL WolfStreamCopyFile(int srcFd,
        NSString *destination,
        unsigned long long expectedSize,
        NSError **error) {
    const char *dstPath = destination.fileSystemRepresentation;
    if (srcFd < 0 || dstPath == NULL || expectedSize > kWolfMaxImportFileBytes) {
        if (error) {
            if (expectedSize > kWolfMaxImportFileBytes) {
                *error = WolfPickerError(@"所选文件超过 64 MiB 上限，无法导入。");
            } else if (srcFd < 0) {
                *error = WolfPickerError(@"无法读取所选文件。");
            } else {
                *error = WolfPickerError(@"无法写入导入临时文件。");
            }
        }
        return NO;
    }
    int dstFd = open(dstPath, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0600);
    if (dstFd < 0) {
        if (error) {
            *error = WolfPickerError(@"无法写入导入临时文件。");
        }
        return NO;
    }

    BOOL ok = NO;
    NSString *failureMessage = nil;
    @try {
        uint8_t buffer[65536];
        unsigned long long total = 0;
        while (total < expectedSize) {
            ssize_t nread = read(srcFd, buffer, sizeof(buffer));
            if (nread < 0) {
                if (errno == EINTR) {
                    continue;
                }
                failureMessage = @"无法读取所选文件。";
                break;
            }
            if (nread == 0) {
                failureMessage = @"所选文件在导入过程中被截断，导入已中止。";
                break;
            }
            total += (unsigned long long)nread;
            if (total > kWolfMaxImportFileBytes || total > expectedSize) {
                failureMessage = @"所选文件超过 64 MiB 上限，无法导入。";
                break;
            }
            ssize_t written = 0;
            while (written < nread) {
                ssize_t nwritten = write(dstFd, buffer + written, (size_t)(nread - written));
                if (nwritten < 0) {
                    if (errno == EINTR) {
                        continue;
                    }
                    failureMessage = @"无法写入导入临时文件。";
                    break;
                }
                if (nwritten == 0) {
                    failureMessage = @"无法写入导入临时文件。";
                    break;
                }
                written += nwritten;
            }
            if (written != nread) {
                break;
            }
        }
        if (failureMessage == nil && total != expectedSize) {
            failureMessage = @"所选文件大小与预期不符，导入已中止。";
        }
        if (failureMessage != nil) {
            if (error) {
                *error = WolfPickerError(failureMessage);
            }
        } else {
            ok = YES;
        }
    } @finally {
        if (close(dstFd) != 0 && ok) {
            ok = NO;
            if (error) {
                *error = WolfPickerError(@"无法写入导入临时文件。");
            }
        }
        if (!ok) {
            unlink(dstPath);
            [[NSFileManager defaultManager] removeItemAtPath:destination error:nil];
        }
    }
    return ok;
}

// UIKit `asCopy:YES` drops copies into the App sandbox's Documents/Inbox (or tmp/Inbox).
// Only resolved regular files strictly inside those sandbox Inbox directories may be
// unlinked after a verified copy; original user files outside them are never removed.
static BOOL WolfResolveAppInboxRegularFile(const char *srcPath, char *resolvedFileOut) {
    if (srcPath == NULL || resolvedFileOut == NULL) {
        return NO;
    }
    NSString *homeNs = [NSHomeDirectory() copy];
    const char *homeFs = homeNs.fileSystemRepresentation;
    char resolvedHome[PATH_MAX];
    if (homeFs == NULL || realpath(homeFs, resolvedHome) == NULL) {
        return NO;
    }
    if (realpath(srcPath, resolvedFileOut) == NULL) {
        return NO;
    }
    size_t homeLen = strlen(resolvedHome);
    if (homeLen == 0 || strncmp(resolvedFileOut, resolvedHome, homeLen) != 0) {
        return NO;
    }
    NSString *home = [homeNs stringByStandardizingPath];
    NSArray<NSString *> *inboxDirs = @[
        [home stringByAppendingPathComponent:@"Documents/Inbox"],
        [home stringByAppendingPathComponent:@"tmp/Inbox"],
    ];
    for (NSString *inboxDir in inboxDirs) {
        char resolvedInbox[PATH_MAX];
        const char *inboxFs = inboxDir.fileSystemRepresentation;
        if (inboxFs == NULL || realpath(inboxFs, resolvedInbox) == NULL) {
            continue;
        }
        size_t inboxLen = strlen(resolvedInbox);
        if (inboxLen <= homeLen || inboxLen >= PATH_MAX - 1) {
            continue;
        }
        if (strncmp(resolvedInbox, resolvedHome, homeLen) != 0
                || resolvedInbox[homeLen] != '/') {
            continue;
        }
        if (strncmp(resolvedFileOut, resolvedInbox, inboxLen) == 0
                && resolvedFileOut[inboxLen] == '/') {
            struct stat lst;
            if (lstat(resolvedFileOut, &lst) == 0 && S_ISREG(lst.st_mode)) {
                return YES;
            }
            return NO;
        }
    }
    return NO;
}

static NSString *WolfCopyIntoAppTemp(NSURL *source, NSError **error) {
    if (source == nil || source.path.length == 0) {
        if (error) {
            *error = WolfPickerError(@"无法读取所选文件。");
        }
        return nil;
    }
    NSNumber *isDirectory = nil;
    [source getResourceValue:&isDirectory forKey:NSURLIsDirectoryKey error:NULL];
    if (isDirectory.boolValue) {
        if (error) {
            *error = WolfPickerError(@"请选择存档文件，而不是文件夹。");
        }
        return nil;
    }
    NSNumber *fileSize = nil;
    [source getResourceValue:&fileSize forKey:NSURLFileSizeKey error:NULL];
    if (fileSize && fileSize.unsignedLongLongValue > kWolfMaxImportFileBytes) {
        if (error) {
            *error = WolfPickerError(@"所选文件超过 64 MiB 上限，无法导入。");
        }
        return nil;
    }

    NSString *srcPathString = [source.path copy];
    const char *srcFsRepr = srcPathString.fileSystemRepresentation;
    size_t srcLen = srcFsRepr != NULL ? strlen(srcFsRepr) : 0;
    if (srcFsRepr == NULL || srcLen == 0 || srcLen >= PATH_MAX) {
        if (error) {
            *error = WolfPickerErrorWithCode(
                    @"无法读取所选文件。", kWolfPickerErrorInvalidUtf8Path);
        }
        return nil;
    }
    char srcFsPath[PATH_MAX];
    memcpy(srcFsPath, srcFsRepr, srcLen + 1);

    BOOL accessingSecurityScope = [source startAccessingSecurityScopedResource];
    int srcFd = open(srcFsPath, O_RDONLY | O_NOFOLLOW | O_CLOEXEC);
    if (srcFd < 0) {
        if (accessingSecurityScope) {
            [source stopAccessingSecurityScopedResource];
        }
        if (error) {
            *error = WolfPickerError(errno == ELOOP
                    ? @"所选文件不能是符号链接。"
                    : @"无法读取所选文件。");
        }
        return nil;
    }

    NSString *result = nil;
    @try {
        struct stat st;
        if (fstat(srcFd, &st) != 0 || !S_ISREG(st.st_mode)) {
            if (error) {
                *error = WolfPickerError(@"请选择常规存档文件，而不是文件夹或特殊文件。");
            }
            return nil;
        }
        if (st.st_size < 0 || (unsigned long long)st.st_size > kWolfMaxImportFileBytes) {
            if (error) {
                *error = WolfPickerError(@"所选文件超过 64 MiB 上限，无法导入。");
            }
            return nil;
        }

        NSString *ext = source.pathExtension.lowercaseString;
        NSString *suffix = ([ext isEqualToString:@"zip"] || [ext isEqualToString:@"sav"])
            ? [NSString stringWithFormat:@".%@", ext]
            : @"";
        NSString *destination = [NSTemporaryDirectory() stringByAppendingPathComponent:
                [NSString stringWithFormat:@"ImoutoLife-import-%@%@", NSUUID.UUID.UUIDString, suffix]];

        NSError *copyError = nil;
        BOOL copied = WolfStreamCopyFile(srcFd, destination, (unsigned long long)st.st_size, &copyError);
        const char *dstFsPath = destination.fileSystemRepresentation;
        struct stat dstStat;
        BOOL verified = copied
            && dstFsPath != NULL
            && stat(dstFsPath, &dstStat) == 0
            && S_ISREG(dstStat.st_mode)
            && dstStat.st_size == st.st_size;
        if (!verified) {
            if (dstFsPath != NULL) {
                unlink(dstFsPath);
            }
            [[NSFileManager defaultManager] removeItemAtPath:destination error:nil];
            if (error) {
                *error = copyError ?: WolfPickerError(@"无法写入导入临时文件。");
            }
            return nil;
        }

        char resolvedInboxSource[PATH_MAX];
        if (WolfResolveAppInboxRegularFile(srcFsPath, resolvedInboxSource)) {
            unlink(resolvedInboxSource);
        }
        result = destination;
        return result;
    } @finally {
        close(srcFd);
        if (accessingSecurityScope) {
            [source stopAccessingSecurityScopedResource];
        }
    }
}

static void WolfReportStatus(uint64_t request_id, NSString *message, int status) {
    const char *text = message.length ? message.UTF8String : "iOS 文件选择器不可用。";
    wolf_ios_picker_result(request_id, text ? text : "", status);
}

static void WolfReportError(uint64_t request_id, NSString *message) {
    WolfReportStatus(request_id, message, kWolfPickerStatusError);
}

static void WolfReportStatusAsync(uint64_t request_id, NSString *message, int status) {
    NSString *copy = [message copy];
    dispatch_async(dispatch_get_main_queue(), ^{
        if (WolfRequestIsCurrent(request_id)) {
            WolfReportStatus(request_id, copy, status);
        }
    });
}

static void WolfReportErrorAsync(uint64_t request_id, NSString *message) {
    WolfReportStatusAsync(request_id, message, kWolfPickerStatusError);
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
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(7.0 * NSEC_PER_SEC)),
            dispatch_get_main_queue(), ^{
        if (g_activePicker != delegate || delegate.presentationCompleted) {
            return;
        }
        if (picker.presentingViewController == nil && root.presentedViewController != picker) {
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
            initForOpeningContentTypes:@[ UTTypeData ] asCopy:YES];
        picker.delegate = delegate;
        picker.allowsMultipleSelection = NO;
        picker.modalPresentationStyle = UIModalPresentationFormSheet;
        picker.presentationController.delegate = delegate;
        delegate.presentedPicker = picker;

        g_activePicker = delegate;
        [root presentViewController:picker animated:YES completion:^{
            delegate.presentationCompleted = YES;
            picker.presentationController.delegate = delegate;
        }];
        WolfSchedulePresentationWatchdog(delegate, root, picker);
    });
}

extern "C" void wolf_ios_present_export_picker(const char *source_path,
        const char *suggested_name,
        uint64_t request_id) {
    const BOOL sourcePathIsNull = (source_path == NULL);
    const size_t sourceCStringLen = source_path != NULL ? strlen(source_path) : 0;
    NSString *source = (!sourcePathIsNull && sourceCStringLen > 0)
            ? [[NSString alloc] initWithUTF8String:source_path]
            : nil;
    NSString *name = suggested_name
            ? [[NSString stringWithUTF8String:suggested_name] copy]
            : nil;
    WolfNoteIssuedRequest(request_id);

    dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
        if (!WolfRequestIsCurrent(request_id)) {
            return;
        }
        const char *sourceFsPath = source.fileSystemRepresentation;
        if (sourcePathIsNull || sourceCStringLen == 0 || source == nil || sourceFsPath == NULL) {
            NSError *pathError = WolfPickerErrorWithCode(
                    @"导出路径无效：不是合法的 UTF-8 文件路径。",
                    kWolfPickerErrorInvalidUtf8Path);
            WolfReportStatusAsync(request_id, pathError.localizedDescription,
                    kWolfPickerStatusInvalidUtf8Path);
            return;
        }
        BOOL sourceIsDirectory = NO;
        BOOL sourceExists = [[NSFileManager defaultManager] fileExistsAtPath:source
                                                                  isDirectory:&sourceIsDirectory];
        if (!sourceExists || sourceIsDirectory) {
            NSError *missingError = WolfPickerErrorWithCode(
                    @"找不到待导出的存档备份。", kWolfPickerErrorExportSourceMissing);
            WolfReportStatusAsync(request_id, missingError.localizedDescription,
                    kWolfPickerStatusExportSourceMissing);
            return;
        }
        int sourceFd = open(sourceFsPath, O_RDONLY | O_NOFOLLOW | O_CLOEXEC);
        if (sourceFd < 0) {
            NSError *openError = WolfPickerErrorWithCode(
                    errno == ELOOP ? @"待导出的路径不是普通文件。" : @"找不到待导出的存档备份。",
                    kWolfPickerErrorExportSourceMissing);
            WolfReportStatusAsync(request_id, openError.localizedDescription,
                    kWolfPickerStatusExportSourceMissing);
            return;
        }
        struct stat sourceStat;
        if (fstat(sourceFd, &sourceStat) != 0 || !S_ISREG(sourceStat.st_mode)) {
            close(sourceFd);
            NSError *typeError = WolfPickerErrorWithCode(
                    @"待导出的路径不是普通文件。", kWolfPickerErrorExportSourceMissing);
            WolfReportStatusAsync(request_id, typeError.localizedDescription,
                    kWolfPickerStatusExportSourceMissing);
            return;
        }
        if (sourceStat.st_size < 0
                || (unsigned long long)sourceStat.st_size > kWolfMaxImportFileBytes) {
            close(sourceFd);
            WolfReportErrorAsync(request_id, @"待导出的存档备份超过 64 MiB 上限。");
            return;
        }
        NSString *sourceExt = source.pathExtension.lowercaseString;
        BOOL sourceIsSav = [sourceExt isEqualToString:@"sav"];
        NSString *defaultExt = sourceIsSav ? @".sav" : @".zip";
        NSString *fileName = name.length
                ? [name componentsSeparatedByString:@"\\"].lastObject.lastPathComponent
                : nil;
        if (!fileName.length || [fileName isEqualToString:@"."]
                || [fileName isEqualToString:@".."]) {
            fileName = sourceIsSav ? @"ImoutoLife-save.sav" : @"ImoutoLife-saves.zip";
        }
        NSString *lowerFileName = fileName.lowercaseString;
        if (![lowerFileName hasSuffix:@".sav"] && ![lowerFileName hasSuffix:@".zip"]) {
            fileName = [fileName stringByAppendingString:defaultExt];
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
                delegate.presentationCompleted = YES;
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
