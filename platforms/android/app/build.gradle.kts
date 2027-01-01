plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "com.inusuku.imoutolife"
    val parsedCompileSdk = System.getenv("IMOUTO_COMPILE_SDK")?.toIntOrNull() ?: 35
    require(parsedCompileSdk >= 35) { "IMOUTO_COMPILE_SDK must be >= 35, got $parsedCompileSdk" }
    compileSdk = parsedCompileSdk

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
    // Override AGP's default `.*` ignore rule so `assets/Data/.staging_stamp` is bundled.
    androidResources {
        noCompress += listOf("pak")
        ignoreAssetsPattern = "!.svn:!.git:!.ds_store:!*.scc:!CVS:!thumbs.db:!picasa.ini:!*~"
    }

    signingConfigs {
        val keystorePath = System.getenv("IMOUTO_KEYSTORE_FILE")
        if (!keystorePath.isNullOrBlank()) {
            val ksFile = file(keystorePath)
            val ksAlias = System.getenv("IMOUTO_KEY_ALIAS").orEmpty()
            val ksPassword = System.getenv("IMOUTO_KEYSTORE_PASSWORD").orEmpty()
            val ksKeyPassword = System.getenv("IMOUTO_KEY_PASSWORD")
                ?.takeIf { it.isNotBlank() }
                ?: ksPassword
            require(ksFile.isFile) {
                "IMOUTO_KEYSTORE_FILE does not exist or is not a file: ${ksFile.path}"
            }
            require(ksAlias.isNotBlank()) {
                "IMOUTO_KEY_ALIAS must be set when IMOUTO_KEYSTORE_FILE is provided"
            }
            require(ksPassword.isNotBlank()) {
                "IMOUTO_KEYSTORE_PASSWORD must be set when IMOUTO_KEYSTORE_FILE is provided"
            }
            create("release") {
                storeFile = ksFile
                storePassword = ksPassword
                keyAlias = ksAlias
                keyPassword = ksKeyPassword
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
    implementation("androidx.appcompat:appcompat:1.7.0")
    implementation("androidx.core:core-ktx:1.15.0")
    implementation("androidx.activity:activity-ktx:1.9.3")
}
