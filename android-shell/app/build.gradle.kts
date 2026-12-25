plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "com.inusuku.imoutolife"
    compileSdk = 35

    defaultConfig {
        applicationId = "com.inusuku.imoutolife"
        // minSdk = 26 enables native AAudio via cpal without bundling oboe/libc++_shared.so.
        minSdk = 26
        targetSdk = 35
        // Strictly greater than v0.1.5 (versionCode = 105) for seamless upgrade installs.
        val parsedVersionCode = System.getenv("IMOUTO_VERSION_CODE")?.toIntOrNull() ?: 106
        require(parsedVersionCode >= 106) { "IMOUTO_VERSION_CODE must be >= 106 to upgrade over v0.1.5 (105), got $parsedVersionCode" }
        versionCode = parsedVersionCode
        versionName = System.getenv("IMOUTO_VERSION_NAME")?.takeIf { it.isNotBlank() } ?: "0.2.0-dev"

        ndk {
            abiFilters += listOf("arm64-v8a")
        }
    }

    // Keep media.pak stored uncompressed inside the APK so AAssetManager::open_asset_fd
    // can provide (fd, startOffset, length) for zero-copy OffsetReadPackSource access.
    androidResources {
        noCompress += listOf("pak")
    }

    signingConfigs {
        val keystorePath = System.getenv("IMOUTO_KEYSTORE_FILE")
        if (!keystorePath.isNullOrBlank()) {
            create("release") {
                storeFile = file(keystorePath)
                storePassword = System.getenv("IMOUTO_KEYSTORE_PASSWORD") ?: ""
                keyAlias = System.getenv("IMOUTO_KEY_ALIAS") ?: ""
                keyPassword = System.getenv("IMOUTO_KEY_PASSWORD") ?: ""
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            isShrinkResources = false
            signingConfigs.findByName("release")?.let { signingConfig = it }
        }
        debug {
            isDebuggable = true
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = "17"
    }

    packaging {
        jniLibs {
            useLegacyPackaging = false
        }
    }
}

dependencies {
    implementation("androidx.games:games-activity:3.0.5")
    implementation("androidx.core:core-ktx:1.15.0")
    implementation("androidx.activity:activity-ktx:1.9.3")
}
