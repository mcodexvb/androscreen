plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "dev.androscreen.client"
    compileSdk = 36

    defaultConfig {
        applicationId = "dev.androscreen.client"
        minSdk = 26
        targetSdk = 36
        versionCode = 12
        versionName = "0.3.8"
    }

    signingConfigs {
        // A fixed, committed debug key so every build (local or CI) can be
        // installed over the previous one. Not for store releases.
        getByName("debug") {
            storeFile = file("debug.keystore")
            storePassword = "android"
            keyAlias = "androiddebugkey"
            keyPassword = "android"
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            // Signed with the debug key so the release APK installs directly
            // while there is no real signing key yet.
            signingConfig = signingConfigs.getByName("debug")
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

kotlin {
    jvmToolchain(17)
}

dependencies {
    // Google's QR scanner UI (runs in Play services; no camera permission).
    implementation("com.google.android.gms:play-services-code-scanner:16.1.0")
    testImplementation("junit:junit:4.13.2")
}
