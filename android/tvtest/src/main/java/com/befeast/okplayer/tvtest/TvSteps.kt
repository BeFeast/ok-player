package com.befeast.okplayer.tvtest

import android.app.Activity
import android.content.Intent
import android.os.Build
import android.os.Bundle
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.By
import androidx.test.uiautomator.BySelector
import androidx.test.uiautomator.StaleObjectException
import androidx.test.uiautomator.UiDevice
import androidx.test.uiautomator.UiObject2
import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith

/** What somebody on the sofa does with the TV remote's buttons. `verify-remote.py` runs these one
 * at a time, plays the phone in between and gives each one its arguments. */
@RunWith(AndroidJUnit4::class)
class TvSteps {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val arguments = InstrumentationRegistry.getArguments()
    private val device = UiDevice.getInstance(instrumentation)
    private val down = { device.pressDPadDown(); Unit }
    private val up = { device.pressDPadUp(); Unit }

    private fun tell(key: String, value: String) =
        instrumentation.sendStatus(Activity.RESULT_FIRST_USER, Bundle().apply { putString(key, value) })

    private fun picture(name: String) {
        val file = File(instrumentation.context.getExternalFilesDir(null), "$name.png")
        // Android can give up on one while a video plays.
        repeat(5) {
            if (device.takeScreenshot(file)) return
            Thread.sleep(500)
        }
        if (name != "failure") throw AssertionError("no picture: $name")
    }

    /** The only way to look at the screen. Android 14 can answer from its cache for many seconds
     * after the screen has changed. */
    private fun find(what: BySelector): UiObject2? {
        if (Build.VERSION.SDK_INT >= 34) instrumentation.uiAutomation.clearCache()
        return device.findObject(what)
    }

    private fun has(what: BySelector) = find(what) != null

    private fun <Result : Any> waitFor(milliseconds: Long, look: () -> Result?): Result? {
        val end = System.currentTimeMillis() + milliseconds
        while (true) {
            look()?.let { return it }
            if (System.currentTimeMillis() > end) return null
            Thread.sleep(150)
        }
    }

    private fun gone(what: BySelector, milliseconds: Long) = waitFor(milliseconds) { if (has(what)) null else true } == true

    private fun see(text: String, seconds: Int = 20): UiObject2 {
        val found = waitFor(seconds * 1000L) { find(By.textContains(text)) }
        if (found == null) picture("failure")
        return checkNotNull(found) { "not on the screen: $text" }
    }

    private fun open() {
        val context = instrumentation.context
        context.startActivity(
            context.packageManager.getLeanbackLaunchIntentForPackage(APP)!!.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
        )
        assertNotNull("the app opens", waitFor(40_000) { find(By.pkg(APP)) })
    }

    /** It keeps the arrows to itself while it is open. */
    private fun closeKeyboard() {
        fun shown() = "mInputShown=true" in device.executeShellCommand("dumpsys input_method")
        val end = System.currentTimeMillis() + 5_000
        while (!shown() && System.currentTimeMillis() < end) Thread.sleep(250)
        if (shown()) device.pressBack()
        while (shown() && System.currentTimeMillis() < end + 5_000) Thread.sleep(250)
    }

    private fun focused(text: String) = has(By.focused(true).textStartsWith(text)) ||
        has(By.focused(true).hasDescendant(By.textStartsWith(text)))

    private fun withFocus(): String = try {
        val found = device.findObjects(By.focused(true)).map { node ->
            node.text ?: node.findObjects(By.textContains("")).mapNotNull(UiObject2::getText).joinToString("/")
        }
        "$found"
    } catch (_: StaleObjectException) {
        "changing"
    }

    /** Moves with the arrows until the row that starts with this text has the focus. */
    private fun focus(text: String, press: () -> Unit) {
        val seen = mutableListOf<String>()
        repeat(12) {
            // A press too many would leave the row behind, so a slow screen gets time.
            val settled = System.currentTimeMillis() + 1_500
            do {
                if (focused(text)) return
                Thread.sleep(100)
            } while (System.currentTimeMillis() < settled)
            seen += withFocus()
            press()
        }
        picture("failure")
        throw AssertionError("the arrows do not reach: $text. They reached: $seen")
    }

    private fun choose(text: String, press: () -> Unit) {
        focus(text, press)
        device.pressDPadCenter()
    }

    private fun openPhoneRemote() {
        see("Last Local", 40)
        // Up reaches the nearest button of the header, and this one is its first.
        for (press in 1..8) {
            if (listOf("Phone remote", "Refresh", "Sign out").any(::focused)) break
            up()
            Thread.sleep(400)
        }
        choose("Phone remote") { device.pressDPadLeft() }
        see("Phone remote: O")
    }

    private fun close() {
        repeat(4) {
            if (!has(By.pkg(APP))) return
            device.pressBack()
            gone(By.pkg(APP), 2_000)
        }
        assertTrue("Back closes the app", !has(By.pkg(APP)))
    }

    @Test
    fun signInAndTurnOn() {
        open()
        see("Connect to Jellyfin")
        picture("1-sign-in")
        val field = checkNotNull(waitFor(5_000) { find(By.clazz("android.widget.EditText")) }) { "the address field" }
        assertTrue("the address field has the focus", field.isFocused)
        field.text = arguments.getString("server")
        closeKeyboard()
        choose("Quick Connect", down)
        see("Last Local", 40)
        picture("2-library")
        openPhoneRemote()
        see("Phone remote: Off")
        tell("okp", "off")
        Thread.sleep(2_000)
        device.pressDPadCenter()
        see("Phone remote: On")
        see("does not let OK Player open by itself")
        // The name comes from Android once it has announced the player.
        see("Your iPhone finds it as")
        picture("3-phone-remote")
        seeWhereToAllow()
        close()
    }

    /** The button leads to Android's own screen, or the page says that there is none. */
    private fun seeWhereToAllow() {
        choose("Allow in Settings", down)
        val left = gone(By.textContains("Phone remote: On"), 8_000)
        picture("3-where-to-allow")
        if (!left) see("has no settings screen for that permission")
        tell("settings", if (left) "opened" else "missing")
        repeat(4) {
            if (waitFor(2_000) { find(By.textContains("Phone remote: On")) } != null) return
            device.pressBack()
        }
        see("Phone remote: On")
    }

    @Test
    fun openTheApp() {
        open()
        see("Last Local", 40)
        tell("okp", "open")
    }

    /** With or without the app on screen before. */
    @Test
    fun readTheCode() {
        see("wants to control OK Player", 30)
        picture("4-code")
        // Six letters, or six digits from an app before pairing version 2. The script knows which.
        val code = find(By.text(Regex("[A-Z]{3} [A-Z]{3}|[0-9]{3} [0-9]{3}").toPattern()))!!.text
        tell("code", code.replace(" ", ""))
        assertTrue("the code goes away", gone(By.textContains("wants to control"), 30_000))
    }

    @Test
    fun closeTheApp() = close()

    @Test
    fun nothingOpened() = assertTrue("the app stays closed", !has(By.pkg(APP)))

    /** The player's picture is on the screen, whatever was there before. */
    @Test
    fun seeTheVideo() {
        assertEquals(APP, device.currentPackageName)
        assertTrue("the library is covered", !has(By.textContains("Phone remote")))
        picture(arguments.getString("name")!!)
    }

    @Test
    fun tryAgain() {
        see("Try again", 60)
        picture("5-failed")
        choose("Try again", down)
        assertTrue("the message goes away", gone(By.textContains("Try again"), 10_000))
    }

    @Test
    fun leaveTheVideo() {
        device.pressBack()
        see("Last Local")
    }

    @Test
    fun turnOff() {
        open()
        openPhoneRemote()
        see("Phone remote: On")
        see("Paired phones")
        picture("7-paired")
        focus("Phone remote", up)
        device.pressDPadCenter()
        see("Phone remote: Off")
    }

    private companion object {
        const val APP = "com.befeast.okplayer.tv"
    }
}
