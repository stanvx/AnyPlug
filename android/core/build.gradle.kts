plugins {
    id("com.android.library")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "com.anyplug.core"
    compileSdk = 34

    defaultConfig {
        // UsbRequest.queue(ByteBuffer) and requestWait(timeout) arrived in 26.
        minSdk = 26
        consumerProguardFiles("consumer-rules.pro")
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = "17"
    }

    lint {
        // Put the findings in the build log, not only in a report file.
        textReport = true
    }
}

dependencies {
    // AndroidX lifecycle (foreground service base)
    // Must be 'api' — AnyPlugService extends LifecycleService
    api("androidx.lifecycle:lifecycle-service:2.6.2")
    // Must be 'api' — Kotlin extensions exposed through public API
    api("androidx.core:core-ktx:1.12.0")
    // Must be 'api' — suspend functions and CoroutineScope in public API
    api("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.7.3")

    // mDNS fallback — exposed through future discovery API
    api("org.jmdns:jmdns:3.5.9")

    // OkHttp — REST probes for layered discovery (SubnetScanner, LastKnownServer).
    // Must be 'api' so app code can construct shared clients if needed.
    api("com.squareup.okhttp3:okhttp:4.12.0")

    // DataStore preferences — last-known-good server cache.
    // Must be 'api' so AnyPlugService can read/write directly.
    api("androidx.datastore:datastore-preferences:1.0.0")

    // X25519 for the pairing, which older versions of Android lack. Apache 2.0, maintained by Google; R8 keeps the few classes
    // that are used.
    implementation("com.google.crypto.tink:tink-android:1.15.0")

    // Notification support (foreground service)
    implementation("androidx.core:core:1.12.0")

    // Test dependencies — JVM-only unit tests for core helpers
    testImplementation("junit:junit:4.13.2")
    testImplementation("org.jetbrains.kotlinx:kotlinx-coroutines-test:1.7.3")
    testImplementation("com.squareup.okhttp3:mockwebserver:4.12.0")
}
