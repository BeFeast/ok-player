package com.befeast.okplayer.tvtest

import android.app.Activity
import android.content.Intent
import android.os.Bundle
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.By
import androidx.test.uiautomator.UiDevice
import androidx.test.uiautomator.UiObject2
import androidx.test.uiautomator.Until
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
        device.takeScreenshot(File(instrumentation.context.getExternalFilesDir(null), "$name.png"))
    }

    private fun see(text: String, seconds: Int = 20): UiObject2 {
        val found = device.wait(Until.findObject(By.textContains(text)), seconds * 1000L)
        if (found == null) picture("failure")
        assertNotNull("not on the screen: $text", found)
        return found
    }

    private fun open() {
        val context = instrumentation.context
        context.startActivity(
            context.packageManager.getLeanbackLaunchIntentForPackage(APP)!!.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
        )
        assertTrue("the app opens", device.wait(Until.hasObject(By.pkg(APP)), 20_000))
    }

    private fun focused(text: String) = device.hasObject(By.focused(true).textContains(text)) ||
        device.hasObject(By.focused(true).hasDescendant(By.textContains(text)))

    /** Moves with the arrows until the row with this text has the focus. */
    private fun focus(text: String, press: () -> Unit) {
        repeat(12) {
            if (focused(text)) return
            press()
            Thread.sleep(400)
        }
        if (focused(text)) return
        picture("failure")
        throw AssertionError("the arrows do not reach: $text")
    }

    private fun choose(text: String, press: () -> Unit) {
        focus(text, press)
        device.pressDPadCenter()
    }

    private fun openPhoneRemote() {
        see("Last Local", 40)
        focus("Movies") { device.pressDPadLeft() }
        choose("Phone remote", up)
        see("Phone remote: O")
    }

    private fun close() {
        repeat(4) {
            if (!device.hasObject(By.pkg(APP))) return
            device.pressBack()
            device.wait(Until.gone(By.pkg(APP)), 2_000)
        }
        assertTrue("Back closes the app", !device.hasObject(By.pkg(APP)))
    }

    @Test
    fun signInAndTurnOn() {
        open()
        see("Connect to Jellyfin")
        picture("1-sign-in")
        val field = device.wait(Until.findObject(By.clazz("android.widget.EditText")), 5_000)
        assertNotNull("the address field", field)
        assertTrue("the address field has the focus", field.isFocused)
        field.text = arguments.getString("server")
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
        picture("3-phone-remote")
        close()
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
        val code = device.findObject(By.text(Regex("[0-9]{3} [0-9]{3}").toPattern())).text
        tell("code", code.replace(" ", ""))
        assertTrue("the code goes away", device.wait(Until.gone(By.textContains("wants to control")), 30_000))
    }

    @Test
    fun closeTheApp() = close()

    @Test
    fun nothingOpened() = assertTrue("the app stays closed", !device.hasObject(By.pkg(APP)))

    /** The player's picture is on the screen, whatever was there before. */
    @Test
    fun seeTheVideo() {
        assertEquals(APP, device.currentPackageName)
        assertTrue("the library is covered", !device.hasObject(By.textContains("Phone remote")))
        picture(arguments.getString("name")!!)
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
