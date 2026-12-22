#include <Foundation/Foundation.h>
#include <UIKit/UIKit.h>
#include <fcntl.h>
#include <stdint.h>
#include <sys/stat.h>
#include <unistd.h>

#include <atomic>

extern "C" void wolf_gdext_ios_picker_result(uint64_t request_id, const char *path, int status);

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

// Request ids are issued monotonically by the Rust side. Each presentation
// records its id before the main-queue block is scheduled; cancelling raises
// the floor past every id issued so far so a block for a cancelled request
// exits without presenting or reporting. Ids issued after a cancel stay above
// the floor and keep working.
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

static UIViewController *WolfRootViewController(void) {
	UIWindow *window = nil;
	id delegate = UIApplication.sharedApplication.delegate;
	if ([delegate respondsToSelector:@selector(window)]) {
		window = [(id<WolfFilePickerWindowDelegate>)delegate window];
	}
	if (!window) {
		for (UIScene *scene in UIApplication.sharedApplication.connectedScenes) {
			if (![scene isKindOfClass:[UIWindowScene class]]) {
				continue;
			}
			for (UIWindow *candidate in ((UIWindowScene *)scene).windows) {
				if (candidate.isKeyWindow) {
					window = candidate;
					break;
				}
			}
			if (window) {
				break;
			}
		}
	}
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

// Streams `input` into a fresh file at `destination`, enforcing the hard byte
// limit while reading and removing any partial output on failure. Takes
// ownership of closing `input`.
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

// Streams `source` into a fresh file at `destination`. The byte counter is the
// only hard size limit: document providers may report no size or understate it
// in NSURLFileSizeKey, so the cap is enforced while reading. The partial file
// is removed on any failure.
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
	// The directory bit is only reliable inside the security scope: for a
	// document-provider URL the path is not readable before the grant.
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
	// Fast path only: a provider may omit the size or understate it, so the
	// streaming copy below enforces the same cap byte by byte.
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
	if (!copied && error) {
		*error = copyError ?: coordinationError ?: WolfPickerError(@"无法读取所选文件。");
	}
	if (scoped) {
		[source stopAccessingSecurityScopedResource];
	}
	return copied ? destination : nil;
}

static void WolfReportError(uint64_t request_id, NSString *message) {
	const char *text = message.length ? message.UTF8String : "iOS 文件选择器不可用。";
	wolf_gdext_ios_picker_result(request_id, text ? text : "", 2);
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
		// Guard against UIKit silently ignoring or dropping the presentation
		// without invoking the completion or dismissal delegate paths.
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
	wolf_gdext_ios_picker_result(self.requestId, text ? text : "", status);
}

- (void)documentPickerWasCancelled:(UIDocumentPickerViewController *)controller {
	[self finishWithStatus:1 path:nil];
}

- (void)presentationControllerDidDismiss:(UIPresentationController *)presentationController {
	[self finishWithStatus:1 path:nil];
}

- (void)documentPicker:(UIDocumentPickerViewController *)controller
		didPickDocumentsAtURLs:(NSArray<NSURL *> *)urls {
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
	// Copy off the main thread so a slow provider cannot freeze the UI. The
	// delegate stays alive through this block (and g_activePicker) until the
	// result is delivered; a cancelled request removes the copied file instead
	// of reporting.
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

		UIDocumentPickerViewController *picker = nil;
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
		picker = [[UIDocumentPickerViewController alloc]
			initWithDocumentTypes:@[ @"public.data", @"public.item" ]
			inMode:UIDocumentPickerModeImport];
#pragma clang diagnostic pop
		picker.delegate = delegate;
		picker.allowsMultipleSelection = NO;
		picker.modalPresentationStyle = UIModalPresentationFormSheet;
		// Set the dismissal delegate before present: if UIKit refuses the
		// presentation, no later completion path will run.
		picker.presentationController.delegate = delegate;
		delegate.presentedPicker = picker;

		g_activePicker = delegate;
		[root presentViewController:picker animated:YES completion:^{
			// `presentationController` can be nil before presentation, so set it
			// again once UIKit has created it.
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
		// Open with O_NOFOLLOW and verify regular-file type and size via fstat
		// so symlinks, special files, and oversized backups cannot be exported.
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
		NSString *fileName = name.lastPathComponent;
		if (!fileName.length) {
			fileName = @"ImoutoLife-saves.zip";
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
			UIDocumentPickerViewController *picker = nil;
			if (@available(iOS 14.0, *)) {
				picker = [[UIDocumentPickerViewController alloc]
					initForExportingURLs:@[ exportURL ]];
			} else {
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
				picker = [[UIDocumentPickerViewController alloc]
					initWithURL:exportURL
					inMode:UIDocumentPickerModeExportToService];
#pragma clang diagnostic pop
			}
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
	// Raise the floor before anything is dismissed: a presentation block still
	// queued on the main queue must not pop a sheet for a request the Rust side
	// has already forgotten.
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
