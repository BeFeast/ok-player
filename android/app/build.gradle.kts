import groovy.json.JsonSlurper
import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.android)
    alias(libs.plugins.kotlin.compose)
}

android {
    namespace = "com.befeast.okplayer.tv"
    compileSdk = 34
    buildToolsVersion = "34.0.0"

    defaultConfig {
        applicationId = "com.befeast.okplayer.tv"
        minSdk = 28 // also in build-core.sh
        targetSdk = 34
        versionCode = 6
        versionName = "0.1.5"
    }

    buildTypes {
        // Only the ABI that build.sh makes the core for: Compose brings a library for every
        // ABI, and a 64-bit device would otherwise choose one without the core.
        debug { ndk { abiFilters += "x86" } }
        // build.sh signs it. No key material is known to this script.
        release {
            isMinifyEnabled = false
            ndk { abiFilters += "armeabi-v7a" }
        }
    }

    buildFeatures {
        compose = true
        buildConfig = true
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    packaging { resources.excludes += "/META-INF/{AL2.0,LGPL2.1}" }
}

kotlin { compilerOptions { jvmTarget.set(JvmTarget.JVM_17) } }

/// The dark roles of brand/palette.json as Compose colours.
abstract class GeneratePalette : DefaultTask() {
    @get:InputFile
    abstract val palette: RegularFileProperty

    @get:OutputDirectory
    abstract val output: DirectoryProperty

    @TaskAction
    fun generate() {
        val roles = (JsonSlurper().parse(palette.get().asFile) as Map<*, *>)["dark"] as Map<*, *>
        val lines = roles.map { (name, value) ->
            val hex = value.toString()
            check(Regex("#[0-9A-F]{6}").matches(hex)) { "Not a colour: $name" }
            "    val $name = Color(0xFF${hex.drop(1)})"
        }
        output.file("Palette.kt").get().asFile.writeText(
            "package com.befeast.okplayer.tv\n\nimport androidx.compose.ui.graphics.Color\n\n" +
                "internal object Palette {\n${lines.joinToString("\n")}\n}\n",
        )
    }
}

val generatePalette = tasks.register<GeneratePalette>("generatePalette") {
    palette.set(rootProject.layout.projectDirectory.file("../brand/palette.json"))
}
androidComponents.onVariants { variant ->
    variant.sources.java?.addGeneratedSourceDirectory(generatePalette, GeneratePalette::output)
}

dependencies {
    implementation(platform(libs.compose.bom))
    implementation(libs.activity.compose)
    implementation(libs.compose.foundation)
    implementation(libs.tv.material)
    implementation(libs.media3.exoplayer)
    implementation(libs.media3.hls)
    implementation(libs.media3.ui)
    implementation(libs.coroutines.android)
    testImplementation(libs.junit)
    testImplementation(libs.json)
    testImplementation(libs.coroutines.test)
}
