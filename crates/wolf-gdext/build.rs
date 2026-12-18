use std::env;

fn main() {
    println!("cargo:rerun-if-changed=src/ios_file_picker.mm");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let host = env::var("HOST").unwrap_or_default();
    if target_os != "ios" || !host.contains("apple-darwin") {
        return;
    }

    let target = env::var("TARGET").unwrap_or_default();
    let target_abi = env::var("CARGO_CFG_TARGET_ABI").unwrap_or_default();
    // `aarch64-apple-ios-sim` reports abi=sim; the older x86_64/i686
    // simulator triples do not, so they are matched by their target name.
    let simulator = target_abi == "sim"
        || target.contains("-ios-sim")
        || target == "x86_64-apple-ios"
        || target == "i686-apple-ios";
    let min_version_flag = if simulator {
        "-mios-simulator-version-min=15.0"
    } else {
        "-mios-version-min=15.0"
    };

    cc::Build::new()
        .cpp(true)
        .file("src/ios_file_picker.mm")
        .flag("-x")
        .flag("objective-c++")
        .flag("-fobjc-arc")
        .flag("-std=c++17")
        .flag(min_version_flag)
        .compile("wolf_ios_file_picker");

    println!("cargo:rustc-link-lib=framework=Foundation");
    println!("cargo:rustc-link-lib=framework=UIKit");
    println!("cargo:rustc-link-lib=framework=CoreFoundation");
}
