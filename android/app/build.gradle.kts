plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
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
        // Yaln覺z em羹lat繹r ABI'si; arm64-v8a sonraki g繹revde eklenir.
        ndk { abiFilters += listOf("x86_64") }
    }

    buildTypes {
        // Bu g繹revde yaln覺z hata ay覺klama anahtar覺yla imzal覺 APK; s羹r羹m imzas覺 sonraki g繹rev.
        debug { isDebuggable = true }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions { jvmTarget = "17" }

    sourceSets["main"].jniLibs.srcDir("src/main/jniLibs")
    packaging { jniLibs { useLegacyPackaging = false } }
}

dependencies {
    // Oturum ve bildirim: oynatma Rust'ta kal�r, Media3 yaln�z platform oturumudur.
    implementation("androidx.media3:media3-session:1.5.1")
    implementation("androidx.media3:media3-datasource:1.5.1")
    implementation("androidx.core:core-ktx:1.15.0")
}
