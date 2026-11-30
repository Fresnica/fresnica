package com.fresnica.sdk.smoke

import android.content.Context
import android.util.Base64
import androidx.test.core.app.ApplicationProvider
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import com.fresnica.sdk.FresnicaSdkApi
import com.fresnica.sdk.NativeSdkException
import com.fresnica.sdk.security.FresnicaSignerAuthorization
import com.fresnica.sdk.security.WalletUnlockKeyStore
import org.json.JSONObject
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import java.util.Arrays

@RunWith(AndroidJUnit4::class)
class ProtectedSorobanSigningInstrumentedTest {
    private val context: Context = ApplicationProvider.getApplicationContext()
    private val fixtureContext: Context = InstrumentationRegistry.getInstrumentation().context

    @Test
    fun releasedNativeSdkSignsLiveBlendTransactionWithPasscode() {
        val fixture = assetJson("protected-soroban-signing-v1.json")
        val signing = assetJson("transaction-signing-v1.json")
        val signer = signing.getJSONArray("cases").getJSONObject(0)
        val transaction = fixture.getJSONObject("transaction")
        val publicKey = fixture.getString("source_account")
        val passcode = "test-passphrase"
        val unsigned = Base64.decode(transaction.getString("unsigned_xdr_base64"), Base64.DEFAULT)
        val original = unsigned.copyOf()
        val expectedSigned =
            Base64.decode(transaction.getString("expected_signed_xdr_base64"), Base64.DEFAULT)

        val api = FresnicaSdkApi()
        val protectedSigner =
            api.protectSecret(signer.getString("secret"), passcode, publicKey)
        val authorization =
            FresnicaSignerAuthorization(WalletUnlockKeyStore(context), api)

        val signed =
            authorization.signWithPasscode(
                protectedSigner.envelopeJson,
                passcode,
                publicKey,
                unsigned,
                fixture.getString("network_passphrase"),
            )

        assertArrayEquals(expectedSigned, signed)
        assertArrayEquals(original, unsigned)

        val wrongNetworkSigned =
            authorization.signWithPasscode(
                protectedSigner.envelopeJson,
                passcode,
                publicKey,
                unsigned,
                fixture.getString("wrong_network_passphrase"),
            )
        assertFalse(Arrays.equals(expectedSigned, wrongNetworkSigned))
        assertArrayEquals(original, unsigned)

        val wrongIdentity =
            runCatching {
                authorization.signWithPasscode(
                    protectedSigner.envelopeJson,
                    passcode,
                    fixture.getString("wrong_signer_public_key"),
                    unsigned,
                    fixture.getString("network_passphrase"),
                )
            }
        assertTrue(wrongIdentity.isFailure)
        assertArrayEquals(original, unsigned)
    }

    @Test
    fun signsDetachedAuthorizationThroughNativeBinding() {
        val case = assetJson("soroban-authorization-signing-v1.json")
            .getJSONArray("cases").getJSONObject(0)
        val publicKey = case.getString("public_key")
        val network = case.getString("network_passphrase")
        val passcode = "test-passphrase"
        val unsigned = Base64.decode(case.getString("unsigned_entry_xdr_base64"), Base64.DEFAULT)
        val original = unsigned.copyOf()
        val expected = Base64.decode(case.getString("signed_entry_xdr_base64"), Base64.DEFAULT)
        val api = FresnicaSdkApi()
        assertTrue(api.version().nativeBindingApiVersion.toInt() == 4)
        val protectedSigner = api.protectSecret(case.getString("secret"), passcode, publicKey)

        fun sign(
            entry: ByteArray = unsigned,
            pass: String = passcode,
            signer: String = publicKey,
            net: String = network,
        ): ByteArray = api.signSorobanAuthorizationXdrWithPasscode(
            protectedSigner.envelopeJson, pass, signer, entry, net,
        )

        val signed = sign()
        assertArrayEquals(expected, signed)
        assertFalse(Arrays.equals(expected, sign(net = "Public Global Stellar Network ; September 2015")))
        assertTrue(runCatching { sign(pass = "wrong-passphrase") }.exceptionOrNull() is NativeSdkException.InvalidPasscode)
        assertTrue(runCatching {
            sign(signer = "GAXUGZINCMWFE5WPBMF4H75RYIH522TEGLZHGI7QXRDNGLEUFZJ4RWNY")
        }.exceptionOrNull() is NativeSdkException.IdentityMismatch)
        assertTrue(runCatching { sign(net = " ") }.exceptionOrNull() is NativeSdkException.InvalidInput)
        assertTrue(runCatching { sign(entry = byteArrayOf(1, 2, 3)) }.exceptionOrNull() is NativeSdkException.InvalidAuthorization)
        assertTrue(runCatching { sign(entry = signed) }.exceptionOrNull() is NativeSdkException.InvalidAuthorization)
        assertArrayEquals(original, unsigned)
    }

    private fun assetJson(name: String): JSONObject =
        fixtureContext.assets.open(name).bufferedReader().use { JSONObject(it.readText()) }
}
