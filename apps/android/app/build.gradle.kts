plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
}

val playBuild = providers.gradleProperty("openuuPlay").orNull?.toBooleanStrict() ?: false
val openuuAbis: List<String> = (project.findProperty("openuuAbis") as? String)
    ?.split(",")
    ?.map { it.trim() }
    ?.filter { it.isNotEmpty() }
    ?: listOf("arm64-v8a", "x86_64")

android {
    namespace = "ren.onekb.openuu"
    compileSdk = if (playBuild) 36 else 35
    ndkVersion = "28.2.13676358"

    defaultConfig {
        applicationId = "ren.onekb.openuu"
        minSdk = 26
        targetSdk = if (playBuild) 36 else 35
        buildConfigField("boolean", "OPENUU_PLAY", playBuild.toString())
        versionCode = 1203
        versionName = "0.12.3"

        ndk {
            abiFilters += openuuAbis
        }

        externalNativeBuild {
            cmake {
                cppFlags += listOf("-std=c++17", "-O2")
                arguments += listOf("-DANDROID_STL=c++_shared")
                arguments += if (playBuild) "-DOPENUU_PLAY=ON" else "-DOPENUU_PLAY=OFF"
            }
        }
    }

    if (playBuild) {
        sourceSets.getByName("release").manifest.srcFile("src/play/AndroidManifest.xml")
        sourceSets.getByName("debug").manifest.srcFile("src/play/AndroidManifest.xml")
    }

    buildTypes {
        release {
            isMinifyEnabled = playBuild
            isShrinkResources = playBuild
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                if (playBuild) "src/play/proguard-rules.pro" else "proguard-rules.pro"
            )
        }
        debug {
            isDebuggable = true
        }
    }

    externalNativeBuild {
        cmake {
            path = file("src/main/cpp/CMakeLists.txt")
            version = "3.22.1"
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = "17"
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
    val composeBom = platform("androidx.compose:compose-bom:2025.04.01")
    implementation(composeBom)

    implementation("androidx.core:core-ktx:1.16.0")
    implementation("androidx.lifecycle:lifecycle-runtime-ktx:2.8.7")
    implementation("androidx.activity:activity-compose:1.10.1")

    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.ui:ui-graphics")
    implementation("androidx.compose.ui:ui-tooling-preview")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.material:material-icons-extended")
    implementation("org.rustls:rustls-platform-verifier:0.2.0")

    debugImplementation("androidx.compose.ui:ui-tooling")
    testImplementation("junit:junit:4.13.2")
    testImplementation("org.jetbrains.kotlinx:kotlinx-coroutines-test:1.10.2")
}
