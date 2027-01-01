#import <Foundation/Foundation.h>
#include <stdbool.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

int wolf_shell_ios_main(void);
void wolf_ios_show_startup_error(void *view, const char *message);
void wolf_ios_set_safe_area_insets(int left, int top, int right, int bottom);
void wolf_ios_notify_lifecycle(int state);
void wolf_ios_notify_audio_interruption(bool began, bool should_resume);
void wolf_ios_notify_audio_route_lost(void);
void wolf_ios_picker_result(uint64_t request_id, const char *path, int status);

void wolf_ios_present_import_picker(uint64_t request_id);
void wolf_ios_present_export_picker(const char *source_path, const char *suggested_name, uint64_t request_id);
void wolf_ios_cancel_picker(void);

#ifdef __cplusplus
}
#endif

@interface WolfIosHostBridge : NSObject

+ (void)prepareHostIntegration;
+ (instancetype)sharedInstance;

@end
