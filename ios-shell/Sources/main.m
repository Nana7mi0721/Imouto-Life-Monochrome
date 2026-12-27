#import <UIKit/UIKit.h>

extern int wolf_shell_ios_main(void);

int main(int argc, char *argv[]) {
    (void)argc;
    (void)argv;
    @autoreleasepool {
        return wolf_shell_ios_main();
    }
}
