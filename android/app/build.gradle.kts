plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.android)
    alias(libs.plugins.kotlin.compose)
}

kotlin {
    compilerOptions {
        jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17)
    }
}

android {
    namespace = "cn.quarkdrive.lite"
    compileSdk = 35

    defaultConfig {
        applicationId = "cn.quarkdrive.lite"
        minSdk = 26
        targetSdk = 35
        versionCode = 10606
        versionName = "1.6.0-beta.6"

        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
        vectorDrawables {
            useSupportLibrary = true
        }

        // Restrict packaged ABIs to only the architectures for which libquark_android.so
        // is actually built, preventing third-party AARs (e.g. androidx.graphics.path)
        // from adding unbacked ABIs that would fail with UnsatisfiedLinkError at runtime.
        val configuredAbis = (project.findProperty("qdlAbis") as? String)
            ?.split(',')
            ?.map { it.trim() }
            ?.filter { it.isNotEmpty() }
            ?.takeIf { it.isNotEmpty() }
            ?: file("src/main/jniLibs")
                .listFiles()
                ?.filter { it.isDirectory && File(it, "libquark_android.so").isFile }
                ?.map { it.name }
                ?.takeIf { it.isNotEmpty() }
            ?: listOf("arm64-v8a")
        ndk {
            abiFilters += configuredAbis
        }
    }

    val releaseKeystorePath = (project.findProperty("qdlKeystorePath") as? String)
        ?: System.getenv("QDL_ANDROID_KEYSTORE_PATH")
    val releaseKeystorePassword = (project.findProperty("qdlKeystorePassword") as? String)
        ?: System.getenv("QDL_ANDROID_KEYSTORE_PASSWORD")
    val releaseKeyAlias = (project.findProperty("qdlKeyAlias") as? String)
        ?: System.getenv("QDL_ANDROID_KEY_ALIAS")
    val releaseKeyPassword = (project.findProperty("qdlKeyPassword") as? String)
        ?: System.getenv("QDL_ANDROID_KEY_PASSWORD")
    val hasReleaseSigning = !releaseKeystorePath.isNullOrBlank()
        && File(releaseKeystorePath).isFile
        && !releaseKeystorePassword.isNullOrBlank()
        && !releaseKeyAlias.isNullOrBlank()
        && !releaseKeyPassword.isNullOrBlank()

    signingConfigs {
        if (hasReleaseSigning) {
            create("release") {
                storeFile = File(releaseKeystorePath!!)
                storePassword = releaseKeystorePassword
                keyAlias = releaseKeyAlias
                keyPassword = releaseKeyPassword
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro"
            )
            signingConfig = if (hasReleaseSigning) {
                signingConfigs.getByName("release")
            } else {
                signingConfigs.getByName("debug")
            }
        }
        debug {
            applicationIdSuffix = ".debug"
            versionNameSuffix = "-debug"
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    buildFeatures {
        compose = true
        buildConfig = true
    }

    packaging {
        jniLibs {
            useLegacyPackaging = false
        }
        resources {
            excludes += "/META-INF/{AL2.0,LGPL2.1}"
        }
    }
}

dependencies {
    implementation(libs.androidx.core.ktx)
    implementation(libs.androidx.lifecycle.runtime.ktx)
    implementation(libs.androidx.lifecycle.runtime.compose)
    implementation(libs.androidx.lifecycle.viewmodel.compose)
    implementation(libs.androidx.activity.compose)
    implementation(platform(libs.androidx.compose.bom))
    implementation(libs.androidx.ui)
    implementation(libs.androidx.ui.graphics)
    implementation(libs.androidx.ui.tooling.preview)
    implementation(libs.androidx.material3)
    implementation(libs.androidx.material.icons.extended)
    implementation(libs.androidx.documentfile)
    implementation(libs.kotlinx.coroutines.android)
    implementation(libs.media3.exoplayer)
    implementation(libs.media3.exoplayer.hls)
    implementation(libs.media3.ui)
    implementation(libs.media3.session)
    implementation(libs.coil.compose)

    debugImplementation(libs.androidx.ui.tooling)
    testImplementation(libs.junit)
    testImplementation(libs.org.json)
}
