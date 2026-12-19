plugins {
    id("com.android.application")
}

android {
    namespace = "app.flowy"
    compileSdk = 35
    ndkVersion = "30.0.16248370"

    defaultConfig {
        applicationId = "app.flowy"
        minSdk = 26
        targetSdk = 35
        versionCode = 1
        versionName = "0.4.0-android-iskelet"
        // Yalnız emülatör ABI'si; arm64-v8a sonraki görevde eklenir.
        ndk { abiFilters += listOf("x86_64") }
    }

    buildTypes {
        // Bu görevde yalnız hata ayıklama anahtarıyla imzalı APK; sürüm imzası sonraki görev.
        debug { isDebuggable = true }
    }

    sourceSets["main"].jniLibs.srcDir("src/main/jniLibs")
    packaging { jniLibs { useLegacyPackaging = false } }
}
