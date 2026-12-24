package com.befeast.okplayer.tv

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent

class MainActivity : ComponentActivity() {
    private val app get() = application as TvApp

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContent { TvScreen(app) }
    }

    override fun onStart() {
        super.onStart()
        app.stage.visible = true
        app.remote.resume()
    }

    override fun onStop() {
        app.stage.visible = false
        // The decoder and the server's conversion go back at once.
        app.session.presentation?.let(app.session::closeVideo)
        super.onStop()
    }
}
