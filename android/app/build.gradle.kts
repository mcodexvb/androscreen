plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

// Set by CI when the signing secrets exist; see .github/workflows/ci.yml.
val privateKeystore = System.getenv("ANDROSCREEN_KEYSTORE")?.let { file(it) }?.takeIf { it.exists() }

android {
    namespace = "dev.androscreen.client"
    compileSdk = 36

    defaultConfig {
        applicationId = "dev.androscreen.client"
        minSdk = 26
        targetSdk = 36
        versionCode = 20
        versionName = "0.3.16"
    }

    signingConfigs {
        // The committed debug key: fine for local builds, but anyone can sign
        // with it, so builds people install come from the private key below.
        getByName("debug") {
            storeFile = file("debug.keystore")
            storePassword = "android"
            keyAlias = "androiddebugkey"
            keyPassword = "android"
        }
        // The private key, provided by CI from repository secrets.
        if (privateKeystore != null) {
            create("private") {
                storeFile = privateKeystore
                storePassword = System.getenv("ANDROSCREEN_KEYSTORE_PASSWORD")
                keyAlias = System.getenv("ANDROSCREEN_KEY_ALIAS") ?: "androscreen"
                keyPassword = System.getenv("ANDROSCREEN_KEYSTORE_PASSWORD")
            }
        }
    }

    buildTypes {
        val signing = signingConfigs.findByName("private") ?: signingConfigs.getByName("debug")
        debug {
            signingConfig = signing
        }
        release {
            isMinifyEnabled = false
            signingConfig = signing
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
