package com.befeast.okplayer.tv

import android.app.Dialog
import android.content.Context
import android.os.Bundle
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.TextView
import androidx.annotation.OptIn
import androidx.compose.ui.graphics.toArgb
import androidx.media3.common.Player
import androidx.media3.common.util.UnstableApi
import androidx.media3.ui.PlayerView

/** Media3's own controls in a window of their own: the TV remote's keys go straight to them,
 * and the library below keeps its focus and place. */
@OptIn(UnstableApi::class)
class VideoWindow(context: Context, private val title: String, private val close: () -> Unit) :
    Dialog(context, android.R.style.Theme_Black_NoTitleBar_Fullscreen) {
    private val view = PlayerView(context).apply {
        setShowBuffering(PlayerView.SHOW_BUFFERING_ALWAYS)
        setShowPreviousButton(false)
        setShowNextButton(false)
        controllerAutoShow = false
    }
    private val opening = TextView(context).apply {
        text = context.getString(R.string.opening, title)
        textSize = 24f
        gravity = Gravity.CENTER
        setTextColor(Palette.text.toArgb())
        setPadding(64, 0, 64, 160)
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(
            FrameLayout(context).apply {
                addView(view, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
                addView(opening, FrameLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT, Gravity.BOTTOM))
            },
        )
        view.requestFocus()
    }

    fun update(player: Player?, showing: Boolean, awake: Boolean) {
        view.player = player
        // Not the view's own switch: Android misses it between showing the window and drawing it.
        val on = WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON
        window?.setFlags(if (awake) on else 0, on)
        opening.visibility = if (showing) View.GONE else View.VISIBLE
    }

    @Deprecated("The platform still calls it for Back.")
    override fun onBackPressed() {
        if (view.isControllerFullyVisible) view.hideController() else close()
    }

    override fun dismiss() {
        view.player = null
        super.dismiss()
    }
}
