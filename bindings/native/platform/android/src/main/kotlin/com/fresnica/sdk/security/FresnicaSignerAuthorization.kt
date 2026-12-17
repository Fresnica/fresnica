package com.fresnica.sdk.security

import com.fresnica.sdk.FresnicaSdkApi
import java.util.concurrent.atomic.AtomicBoolean
import javax.crypto.Cipher

/** Native-only authorization for Fresnica protected software signers on Android. */
class FresnicaSignerAuthorization(
    private val keyStore: WalletUnlockKeyStore,
    private val core: FresnicaSdkApi = FresnicaSdkApi(),
) : AutoCloseable {

    fun beginSystemAuthDomainEnrollment(): DomainEnrollmentSession =
        DomainEnrollmentSession(keyStore.beginDomainEnrollment())

    fun finishSystemAuthDomainEnrollment(session: DomainEnrollmentSession) {
        session.consume()
        keyStore.finishDomainEnrollment(session.storeSession)
    }

    fun cancelSystemAuthDomainEnrollment(session: DomainEnrollmentSession) {
        if (session.tryConsume()) keyStore.cancelDomainEnrollment(session.storeSession)
    }

    fun beginFirstReviewedDomainEnrollment(): DomainEnrollmentSession =
        DomainEnrollmentSession(keyStore.beginFirstReviewedDomain())

    fun finishFirstReviewedDomainEnrollment(session: DomainEnrollmentSession) {
        session.consume()
        keyStore.finishFirstReviewedDomain(session.storeSession)
    }

    fun hasSystemAuthDomain(): Boolean = keyStore.hasDomain()

    /** Verify passphrase + protected envelope + expected signer identity without exposing key bytes. */
    fun verifyProtectedSignerPassphrase(
        envelopeJson: String,
        appPasscode: String,
        expectedSignerPublicKey: String,
    ) {
        val unlockKey = core.deriveUnlockKey(envelopeJson, appPasscode, expectedSignerPublicKey)
        try {
            require(unlockKey.size == WalletUnlockKeyStore.UNLOCK_KEY_BYTES) {
                "SDK returned an invalid WalletUnlockKey length"
            }
        } finally {
            unlockKey.fill(0)
        }
    }

    /** Passcode-authenticated signer registration; no biometric operation occurs here. */
    fun registerSignerSystemAuth(
        envelopeJson: String,
        appPasscode: String,
        expectedSignerPublicKey: String,
    ) {
        val unlockKey = core.deriveUnlockKey(envelopeJson, appPasscode, expectedSignerPublicKey)
        try {
            require(unlockKey.size == WalletUnlockKeyStore.UNLOCK_KEY_BYTES) {
                "SDK returned an invalid WalletUnlockKey length"
            }
            keyStore.enrollSigner(expectedSignerPublicKey, envelopeJson, unlockKey)
        } finally {
            unlockKey.fill(0)
        }
    }

    data class SignerEnrollment(val envelopeJson: String, val expectedSignerPublicKey: String)

    /** Verify all requested passcodes and publish the wrapped signer records as one batch. */
    fun registerSignersSystemAuth(signers: List<SignerEnrollment>, appPasscode: String) {
        keyStore.enrollSigners(signers.map { signer ->
            WalletUnlockKeyStore.SignerEnrollment(signer.expectedSignerPublicKey, signer.envelopeJson) {
                core.deriveUnlockKey(signer.envelopeJson, appPasscode, signer.expectedSignerPublicKey)
            }
        })
    }

    fun reviewedSigningEnrollmentReceipt(signers: List<SignerEnrollment>): String? {
        val exactSigners = signers.associate { it.expectedSignerPublicKey to it.envelopeJson }
        require(exactSigners.size == signers.size) { "Duplicate signer enrollment" }
        return keyStore.reviewedEnrollmentReceipt(exactSigners)
    }

    fun isSignerSystemAuthEnrolled(envelopeJson: String, expectedSignerPublicKey: String): Boolean =
        keyStore.isEnrolled(expectedSignerPublicKey, envelopeJson)

    fun removeSignerSystemAuth(expectedSignerPublicKey: String) {
        keyStore.deleteSigner(expectedSignerPublicKey)
    }

    fun removeSystemAuthDomain() {
        keyStore.deleteDomain()
    }

    fun beginSystemAuthSign(
        envelopeJson: String,
        expectedSignerPublicKey: String,
        transactionXdr: ByteArray,
        networkPassphrase: String,
    ): SigningSession = SigningSession(
        storeSession = keyStore.beginUnlock(expectedSignerPublicKey, envelopeJson),
        xdr = transactionXdr.copyOf(),
    ) { unlockKey, reviewedXdr ->
        core.signTransactionXdr(
            envelopeJson,
            unlockKey,
            expectedSignerPublicKey,
            reviewedXdr,
            networkPassphrase,
        )
    }

    fun beginSystemAuthSorobanAuthorizationSign(
        envelopeJson: String,
        expectedSignerPublicKey: String,
        authorizationEntryXdr: ByteArray,
        networkPassphrase: String,
    ): SigningSession = SigningSession(
        storeSession = keyStore.beginUnlock(expectedSignerPublicKey, envelopeJson),
        xdr = authorizationEntryXdr.copyOf(),
    ) { unlockKey, reviewedXdr ->
        core.signSorobanAuthorizationXdr(
            envelopeJson,
            unlockKey,
            expectedSignerPublicKey,
            reviewedXdr,
            networkPassphrase,
        )
    }

    fun finishSystemAuthSign(session: SigningSession): ByteArray {
        session.consume()
        try {
            val unlockKey = keyStore.finishUnlock(session.storeSession)
            try {
                require(unlockKey.size == WalletUnlockKeyStore.UNLOCK_KEY_BYTES) {
                    "Stored WalletUnlockKey has an invalid length"
                }
                return session.sign(unlockKey, session.xdr)
            } finally {
                unlockKey.fill(0)
            }
        } finally {
            session.clearXdr()
        }
    }

    fun cancelSystemAuthSign(session: SigningSession) {
        session.consume()
        session.clearXdr()
    }

    fun beginSystemAuthMessageSign(
        envelopeJson: String,
        expectedSignerPublicKey: String,
        message: ByteArray,
    ): MessageSigningSession = MessageSigningSession(
        storeSession = keyStore.beginUnlock(expectedSignerPublicKey, envelopeJson),
        envelopeJson = envelopeJson,
        expectedSignerPublicKey = expectedSignerPublicKey,
        message = message.copyOf(),
    )

    fun finishSystemAuthMessageSign(session: MessageSigningSession): ByteArray {
        session.consume()
        try {
            val unlockKey = keyStore.finishUnlock(session.storeSession)
            try {
                require(unlockKey.size == WalletUnlockKeyStore.UNLOCK_KEY_BYTES) {
                    "Stored WalletUnlockKey has an invalid length"
                }
                return core.signMessage(
                    session.envelopeJson,
                    unlockKey,
                    session.expectedSignerPublicKey,
                    session.message,
                )
            } finally {
                unlockKey.fill(0)
            }
        } finally {
            session.clearMessage()
        }
    }

    fun cancelSystemAuthMessageSign(session: MessageSigningSession) {
        session.consume()
        session.clearMessage()
    }

    fun signMessageWithPasscode(
        envelopeJson: String,
        appPasscode: String,
        expectedSignerPublicKey: String,
        message: ByteArray,
    ): ByteArray = core.signMessageWithPasscode(
        envelopeJson,
        appPasscode,
        expectedSignerPublicKey,
        message,
    )

    fun signWithPasscode(
        envelopeJson: String,
        appPasscode: String,
        expectedSignerPublicKey: String,
        transactionXdr: ByteArray,
        networkPassphrase: String,
    ): ByteArray {
        val unlockKey = core.deriveUnlockKey(envelopeJson, appPasscode, expectedSignerPublicKey)
        try {
            return core.signTransactionXdr(
                envelopeJson,
                unlockKey,
                expectedSignerPublicKey,
                transactionXdr,
                networkPassphrase,
            )
        } finally {
            unlockKey.fill(0)
        }
    }

    override fun close() { core.close() }

    class DomainEnrollmentSession internal constructor(
        internal val storeSession: WalletUnlockKeyStore.DomainEnrollmentSession,
    ) {
        private val consumed = AtomicBoolean(false)
        val cipher: Cipher get() = storeSession.cipher
        internal fun consume() { check(consumed.compareAndSet(false, true)) { "Domain enrollment session has already been consumed" } }
        internal fun tryConsume(): Boolean = consumed.compareAndSet(false, true)
    }

    class MessageSigningSession internal constructor(
        internal val storeSession: WalletUnlockKeyStore.UnlockSession,
        internal val envelopeJson: String,
        internal val expectedSignerPublicKey: String,
        message: ByteArray,
    ) {
        private val consumed = AtomicBoolean(false)
        internal var message: ByteArray = message
            private set
        val cipher: Cipher get() = storeSession.cipher
        internal fun consume() { check(consumed.compareAndSet(false, true)) { "Message signing session has already been consumed" } }
        internal fun clearMessage() { message.fill(0); message = ByteArray(0) }
    }

    class SigningSession internal constructor(
        internal val storeSession: WalletUnlockKeyStore.UnlockSession,
        xdr: ByteArray,
        internal val sign: (unlockKey: ByteArray, reviewedXdr: ByteArray) -> ByteArray,
    ) {
        private val consumed = AtomicBoolean(false)
        internal var xdr: ByteArray = xdr
            private set
        val cipher: Cipher get() = storeSession.cipher
        internal fun consume() { check(consumed.compareAndSet(false, true)) { "Signing session has already been consumed" } }
        internal fun clearXdr() { xdr.fill(0); xdr = ByteArray(0) }
    }
}
