package com.anyplug.tv.ui

import androidx.activity.ComponentActivity
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.test.ext.junit.runners.AndroidJUnit4
import com.anyplug.pairing.PairingActions
import com.anyplug.pairing.PairingState
import com.anyplug.pairing.PairingText
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.annotation.Config

@RunWith(AndroidJUnit4::class)
@Config(sdk = [28])
class TvPairingTest {
    @get:Rule
    val composeTestRule = createAndroidComposeRule<ComponentActivity>()

    private val changes = mutableListOf<Boolean>()

    private fun show(state: PairingState) = composeTestRule.setContent {
        TvPairedComputers(state, PairingActions({}, {}, {}, { changes += it }, { _, _ -> }, {}))
    }

    @Test
    fun theCodeIsShownWhilePairing() {
        show(PairingState(code = "7K2M-Q9XD-4HVT"))
        composeTestRule.onNodeWithText("7K2M-Q9XD-4HVT").assertExists()
        composeTestRule.onNodeWithText("Cancel pairing").assertExists()
    }

    @Test
    fun allowingEveryoneNeedsConfirmation() {
        show(PairingState())
        composeTestRule.onNodeWithText("Turn on").performClick()
        composeTestRule.onNodeWithText(PairingText.WARNING_TITLE).assertExists()
        assertEquals(emptyList<Boolean>(), changes)
        composeTestRule.onNodeWithText("Allow everyone").performClick()
        assertEquals(listOf(true), changes)
    }
}
