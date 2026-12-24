import org.jetbrains.kotlin.gradle.dsl.JvmTarget

// The TV's side of verify-remote.py. It runs in a process of its own: Android stops an app
// whose own test ends, and the check is about an app that keeps answering while it is closed.
plugins {
    alias(libs.plugins.android.test)
    alias(libs.plugins.kotlin.android)
}

android {
    namespace = "com.befeast.okplayer.tvtest"
    compileSdk = 34
    buildToolsVersion = "34.0.0"
    targetProjectPath = ":app"
    experimentalProperties["android.experimental.self-instrumenting"] = true

    defaultConfig {
        minSdk = 28
        targetSdk = 34
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

kotlin { compilerOptions { jvmTarget.set(JvmTarget.JVM_17) } }

dependencies {
    implementation(libs.test.runner)
    implementation(libs.test.junit)
    implementation(libs.test.uiautomator)
}
