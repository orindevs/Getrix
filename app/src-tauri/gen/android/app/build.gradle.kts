import java.util.Properties
import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("rust")
    id("com.chaquo.python")
}

val tauriProperties = Properties().apply {
    val propFile = file("tauri.properties")
    if (propFile.exists()) {
        propFile.inputStream().use { load(it) }
    }
}

android {
    compileSdk = 36 // oxide toolchain platform; deps (material 1.13) require 36
    namespace = "com.getrix.orin"
    defaultConfig {
        manifestPlaceholders["usesCleartextTraffic"] = "false"
        applicationId = "com.getrix.orin"
        minSdk = 24
        targetSdk = 36
        versionCode = tauriProperties.getProperty("tauri.android.versionCode", "1").toInt()
        versionName = tauriProperties.getProperty("tauri.android.versionName", "1.0")
        // Chaquopy requires explicit abiFilters. arm64 = phones,
        // x86_64 = emulator. (RustPlugin abi flavors further split APKs.)
        ndk { abiFilters += listOf("arm64-v8a", "x86_64") }
    }
    // Distribution flavors (dimension 2; RustPlugin adds "abi" dimension).
    // full: GitHub APK, YouTube + yt-dlp self-update, QuickJS (full jniLibs).
    // play: Play AAB, YouTube blocked at compile time in Rust
    //       (Cargo feature play-safe, wired in RustPlugin/BuildTask),
    //       yt-dlp pinned in AAB, no self-update, no QuickJS.
    flavorDimensions += "distribution"
    productFlavors {
        create("full") {
            dimension = "distribution"
            applicationIdSuffix = ".full"
            buildConfigField("boolean", "YOUTUBE_ENABLED", "true")
            buildConfigField("boolean", "YTDLP_SELF_UPDATE", "true")
            buildConfigField("String", "FLAVOR_NAME", "\"full\"")
        }
        create("play") {
            dimension = "distribution"
            buildConfigField("boolean", "YOUTUBE_ENABLED", "false")
            buildConfigField("boolean", "YTDLP_SELF_UPDATE", "false")
            buildConfigField("String", "FLAVOR_NAME", "\"play\"")
        }
    }
    buildTypes {
        getByName("debug") {
            manifestPlaceholders["usesCleartextTraffic"] = "true"
            isDebuggable = true
            isJniDebuggable = true
            isMinifyEnabled = false
            packaging {
                jniLibs.keepDebugSymbols.add("*/arm64-v8a/*.so")
                jniLibs.keepDebugSymbols.add("*/armeabi-v7a/*.so")
                jniLibs.keepDebugSymbols.add("*/x86/*.so")
                jniLibs.keepDebugSymbols.add("*/x86_64/*.so")
            }
        }
        getByName("release") {
            optimization {
               enable = true
            }
            proguardFiles(
                *fileTree(".") {
                  include("**/*.pro")
                  exclude("build/**")
                }.files.toTypedArray()
            )
        }
    }
    packaging {
        // extractNativeLibs=true (libqjs.so must be a real executable
        // file in nativeLibraryDir); AGP forbids the manifest attr.
        jniLibs.useLegacyPackaging = true
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_1_8
        targetCompatibility = JavaVersion.VERSION_1_8
    }
    buildFeatures {
        buildConfig = true
    }
}

kotlin {
    compilerOptions {
        jvmTarget = JvmTarget.JVM_1_8
    }
}

// Chaquopy: embedded CPython 3.12 runs the bundled yt-dlp zipapp
// (assets/yt-dlp, Unlicense). Applied module-wide because Gradle
// plugins cannot be flavor-scoped; flavor policy lives in
// src/full|play YtDlpFlavor.kt + BuildConfig + Rust features.
// buildPython must match embedded major.minor (Chaquopy 17).
chaquopy {
    defaultConfig {
        version = "3.12"
        buildPython = listOf("/usr/bin/python3.12")
    }
}

rust {
    rootDirRel = "../../../"
}

dependencies {
    implementation("androidx.webkit:webkit:1.14.0")
    implementation("androidx.core:core-ktx:1.15.0")
    implementation("androidx.appcompat:appcompat:1.7.1")
    implementation("androidx.activity:activity-ktx:1.10.1")
    implementation("com.google.android.material:material:1.12.0")
    implementation("androidx.lifecycle:lifecycle-process:2.10.0")
    testImplementation("junit:junit:4.13.2")
    androidTestImplementation("androidx.test.ext:junit:1.1.4")
    androidTestImplementation("androidx.test.espresso:espresso-core:3.5.0")
}

apply(from = file("tauri.build.gradle.kts"))
