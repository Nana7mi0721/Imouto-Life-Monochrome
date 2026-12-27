#import <UIKit/UIKit.h>

#import "WolfIosHostBridge.h"

int main(int argc, char *argv[]) {
    (void)argc;
    (void)argv;
    @autoreleasepool {
        [WolfIosHostBridge prepareHostIntegration];
        return wolf_shell_ios_main();
    }
}
