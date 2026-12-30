plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

// Surum imzasi yalniz ortam degiskenlerinden okunur; anahtar ve parola depoda tutulmaz.
val releaseSigningVars = listOf(
    "FLOWY_ANDROID_KEYSTORE",
    "FLOWY_ANDROID_KEYSTORE_PASSWORD",
    "FLOWY_ANDROID_KEY_ALIAS",
    "FLOWY_ANDROID_KEY_PASSWORD",
)
val missingSigningVars = releaseSigningVars.filter { System.getenv(it).isNullOrBlank() }
// Surum derlemesi (assembleRelease/bundleRelease) istendi mi: ABI bolmeleri yalniz onda acilir.
val isReleaseBuild = gradle.startParameter.taskNames.any { it.contains("release", ignoreCase = true) }

val copyDistributionNotices = tasks.register<Sync>("copyDistributionNotices") {
    val repoRoot = rootProject.projectDir.parentFile
    for (name in listOf("THIRD_PARTY_NOTICES.md", "LICENSE")) {
        val source = repoRoot.resolve(name)
        inputs.file(source)
        from(source)
    }
    into(layout.buildDirectory.dir("generated/assets/distributionNotices"))
}

android {
    namespace = "app.flowy"
    compileSdk = 35
    ndkVersion = "30.0.16248370"

    defaultConfig {
        applicationId = "app.flowy"
        // Deneme derlemesi (FLOWY_DENEME) kurulu Flowy'nin yaninda ayri uygulama olarak durur.
        val trial = System.getenv("FLOWY_DENEME") != null
        if (trial) applicationIdSuffix = ".deneme"
        manifestPlaceholders["appLabel"] = if (trial) "Flowy Deneme" else "Flowy"
        minSdk = 26
        targetSdk = 35
        // Surum kurali: ortak surumde versionName "X.Y.Z", eski surumlerde "X.Y.Z-android.N".
        // versionCode HER yeni Android surumunde tam 1 artar. X.Y.Z ile X.Y.Z-android.1 ayni surumdur.
        versionCode = 16
        versionName = "0.5.11"
        // Hata ayiklama: yalniz emulator ABI'si. Surumde ABI bolmeleri (asagida) kullanilir.
        if (!isReleaseBuild) ndk { abiFilters += listOf("x86_64") }
    }

    // Surum: arm64-v8a ve x86_64 icin ayri APK (kutuphaneler jniLibs'te hazir olmali).
    splits {
        abi {
            isEnable = isReleaseBuild
            reset()
            include("arm64-v8a", "x86_64")
            isUniversalApk = false
        }
    }

    signingConfigs {
        create("release") {
            if (missingSigningVars.isEmpty()) {
                storeFile = file(System.getenv("FLOWY_ANDROID_KEYSTORE"))
                storePassword = System.getenv("FLOWY_ANDROID_KEYSTORE_PASSWORD")
                keyAlias = System.getenv("FLOWY_ANDROID_KEY_ALIAS")
                keyPassword = System.getenv("FLOWY_ANDROID_KEY_PASSWORD")
            }
            // Xiaomi gibi bazi yukleyiciler yalniz v1 (JAR) imzasini kabul eder: v1+v2+v3 birlikte.
            enableV1Signing = true
            enableV2Signing = true
            enableV3Signing = true
        }
    }

    buildTypes {
        // Hata ayiklama derlemesi etkilenmez: Android'in kendi hata ayiklama anahtariyla imzalanir.
        debug { isDebuggable = true }
        release {
            isDebuggable = false
            isMinifyEnabled = false
            signingConfig = signingConfigs.getByName("release")
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions { jvmTarget = "17" }

    // Gorev saglayicisi dogrudan verilince AGP gorevi calistirmiyor; klasor + preBuild bagi gerekir.
    sourceSets["main"].assets.srcDir(layout.buildDirectory.dir("generated/assets/distributionNotices").get().asFile)
    sourceSets["main"].jniLibs.srcDir("src/main/jniLibs")
    packaging { jniLibs { useLegacyPackaging = false } }
}

dependencies {
    // Oturum ve bildirim: oynatma Rust'ta kalýr, Media3 yalnýz platform oturumudur.
    implementation("androidx.media3:media3-session:1.5.1")
    implementation("androidx.media3:media3-datasource:1.5.1")
    implementation("androidx.core:core-ktx:1.15.0")
    // QR ile eslesme (Google Play Hizmetleri/ML Kit YOK): CameraX 1.4.1 + zxing core 3.5.3.
    implementation("androidx.activity:activity:1.9.3")
    implementation("androidx.camera:camera-camera2:1.4.1")
    implementation("androidx.camera:camera-lifecycle:1.4.1")
    implementation("androidx.camera:camera-view:1.4.1")
    implementation("com.google.zxing:core:3.5.3")
}

// Surum derlemesi imza degiskenleri olmadan baslamaz (sessizce imzasiz APK uretilmez).
val checkReleaseSigning = tasks.register("checkReleaseSigning") {
    doLast {
        if (missingSigningVars.isNotEmpty()) {
            throw GradleException(
                "Surum imzasi icin su ortam degiskenleri tanimli olmali: " +
                    missingSigningVars.joinToString(", ")
            )
        }
        if (!file(System.getenv("FLOWY_ANDROID_KEYSTORE")).isFile) {
            throw GradleException("FLOWY_ANDROID_KEYSTORE ile belirtilen anahtar dosyasi bulunamadi.")
        }
    }
}
tasks.configureEach {
    if (name == "preBuild") dependsOn(copyDistributionNotices)
    if (name == "preReleaseBuild") dependsOn(checkReleaseSigning)
}
