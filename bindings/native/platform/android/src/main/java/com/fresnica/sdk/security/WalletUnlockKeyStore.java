package com.fresnica.sdk.security;

import android.content.Context;
import android.content.SharedPreferences;
import android.os.Build;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.util.Base64;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.security.GeneralSecurityException;
import java.security.KeyFactory;
import java.security.KeyPairGenerator;
import java.security.KeyStore;
import java.security.MessageDigest;
import java.security.PrivateKey;
import java.security.ProviderException;
import java.security.PublicKey;
import java.security.SecureRandom;
import java.security.spec.MGF1ParameterSpec;
import java.security.spec.X509EncodedKeySpec;
import java.util.Arrays;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.TreeMap;
import java.util.UUID;

import javax.crypto.Cipher;
import javax.crypto.spec.OAEPParameterSpec;
import javax.crypto.spec.PSource;

/**
 * Device-level system-auth protection domain for Fresnica WalletUnlockKeys.
 *
 * <p>One auth-bound AndroidKeyStore RSA private key protects all local software signers on this
 * installation. The public key can wrap a newly derived per-signer WalletUnlockKey without user
 * authentication. The private key requires strong biometric authentication for every unwrap.
 * Each signer still has an independent Core envelope and WalletUnlockKey; only the OS protection
 * domain is shared.
 */
public final class WalletUnlockKeyStore {
    public static final int UNLOCK_KEY_BYTES = 32;

    private static final String KEYSTORE = "AndroidKeyStore";
    private static final String PREFS = "fresnica_system_auth_domain_v2";
    private static final String ACTIVE_ALIAS = "active_alias";
    private static final String SIGNER_PREFIX = "signer.";
    private static final String ALIAS_PREFIX = "fresnica.systemauth.";
    private static final String TRANSFORMATION = "RSA/ECB/OAEPWithSHA-256AndMGF1Padding";
    private static final int RSA_KEY_BITS = 2048;
    private static final int CHALLENGE_BYTES = 32;
    private static final OAEPParameterSpec OAEP_PARAMETERS = new OAEPParameterSpec(
            "SHA-256",
            "MGF1",
            MGF1ParameterSpec.SHA1,
            PSource.PSpecified.DEFAULT);

    private final SharedPreferences preferences;
    // All stores for this process use the same named preferences; mutations serialize on that object.
    private static long enrollmentRevision;

    public WalletUnlockKeyStore(Context context) {
        Context applicationContext = context.getApplicationContext();
        preferences = applicationContext.getSharedPreferences(PREFS, Context.MODE_PRIVATE);
    }

    /** Creates a pending device protection domain and an authenticated proof operation. */
    public DomainEnrollmentSession beginDomainEnrollment()
            throws GeneralSecurityException, IOException {
        String alias = ALIAS_PREFIX + UUID.randomUUID();
        generateUserAuthKeyPair(alias);
        byte[] challenge = new byte[CHALLENGE_BYTES];
        new SecureRandom().nextBytes(challenge);
        try {
            byte[] ciphertext = encryptWithPublicKey(alias, challenge);
            Cipher cipher = decryptCipher(alias);
            return new DomainEnrollmentSession(alias, cipher, ciphertext, challenge);
        } catch (GeneralSecurityException | IOException error) {
            Arrays.fill(challenge, (byte) 0);
            deleteAlias(alias);
            throw error;
        }
    }

    static boolean mayInitializeReviewedDomain(Map<String, ?> values) {
        return !values.containsKey(ACTIVE_ALIAS) &&
                values.keySet().stream().noneMatch(key -> key.startsWith(SIGNER_PREFIX));
    }

    /** An unavailable or inconsistent domain is not necessarily absent. Do not replace it. */
    public DomainEnrollmentSession beginFirstReviewedDomain() throws GeneralSecurityException, IOException {
        synchronized (preferences) {
            if (!mayInitializeReviewedDomain(preferences.getAll())) {
                throw new GeneralSecurityException("Existing system-auth domain cannot be replaced");
            }
            return beginDomainEnrollment();
        }
    }

    public void finishFirstReviewedDomain(DomainEnrollmentSession session)
            throws GeneralSecurityException, IOException {
        synchronized (preferences) {
            if (!mayInitializeReviewedDomain(preferences.getAll())) {
                cancelDomainEnrollment(session);
                throw new GeneralSecurityException("System-auth state changed during enrollment");
            }
            finishDomainEnrollment(session);
        }
    }

    /** Commits the pending domain only after BiometricPrompt authorized the private-key Cipher. */
    public void finishDomainEnrollment(DomainEnrollmentSession session)
            throws GeneralSecurityException, IOException {
        synchronized (preferences) {
            byte[] clear = null;
            boolean committed = false;
            try {
                clear = session.cipher.doFinal(session.ciphertext);
                if (!MessageDigest.isEqual(clear, session.challenge)) {
                    throw new GeneralSecurityException("System-auth domain challenge verification failed");
                }

                String previousAlias = activeAlias();
                enrollmentRevision++;
                commitDomainRecords(preferences, session.alias);
                committed = true;
                if (previousAlias != null && !previousAlias.equals(session.alias)) {
                    deleteAliasQuietly(previousAlias);
                }
            } finally {
                if (!committed) deleteAliasQuietly(session.alias);
                if (clear != null) Arrays.fill(clear, (byte) 0);
                session.clear();
            }
        }
    }

    public void cancelDomainEnrollment(DomainEnrollmentSession session)
            throws GeneralSecurityException, IOException {
        try {
            deleteAlias(session.alias);
        } finally {
            session.clear();
        }
    }

    /** Returns whether the device-level protection domain is currently usable. */
    public boolean hasDomain() {
        try {
            String alias = activeAlias();
            return alias != null && keyStore().containsAlias(alias);
        } catch (Exception ignored) {
            return false;
        }
    }

    @FunctionalInterface
    public interface UnlockKeySource {
        byte[] derive() throws GeneralSecurityException, IOException;
    }

    public static final class SignerEnrollment {
        private final String signerId;
        private final String envelopeJson;
        private final UnlockKeySource unlockKeySource;

        public SignerEnrollment(String signerId, String envelopeJson, UnlockKeySource unlockKeySource) {
            this.signerId = signerId;
            this.envelopeJson = envelopeJson;
            this.unlockKeySource = unlockKeySource;
        }
    }

    /** Stage only wrapped records; don't write any of them until all derivations succeed. */
    public void enrollSigners(List<SignerEnrollment> enrollments)
            throws GeneralSecurityException, IOException {
        if (enrollments.isEmpty()) throw new GeneralSecurityException("Signer enrollment is empty");

        String alias;
        long revision;
        Map<String, String> previous = new LinkedHashMap<>();
        synchronized (preferences) {
            alias = requireActiveAlias();
            revision = enrollmentRevision;
            for (SignerEnrollment signer : enrollments) {
                String key = recordKey(signer.signerId);
                if (previous.containsKey(key)) {
                    throw new GeneralSecurityException("Duplicate signer enrollment");
                }
                previous.put(key, preferences.getString(key, null));
            }
        }

        Map<String, String> staged = new LinkedHashMap<>();
        for (SignerEnrollment signer : enrollments) {
            byte[] unlockKey = signer.unlockKeySource.derive();
            byte[] ciphertext = null;
            try {
                if (unlockKey == null || unlockKey.length != UNLOCK_KEY_BYTES) {
                    throw new GeneralSecurityException("WalletUnlockKey must be exactly 32 bytes");
                }
                String key = recordKey(signer.signerId);
                String digest = envelopeDigest(signer.envelopeJson);
                StoredRecord existing = decodeRecord(previous.get(key));
                if (existing != null && alias.equals(existing.alias) && digest.equals(existing.envelopeDigest)) {
                    continue;
                }
                ciphertext = encryptWithPublicKey(alias, unlockKey);
                staged.put(key, new StoredRecord(alias, digest, ciphertext).encode());
            } finally {
                if (unlockKey != null) Arrays.fill(unlockKey, (byte) 0);
                if (ciphertext != null) Arrays.fill(ciphertext, (byte) 0);
            }
        }

        synchronized (preferences) {
            if (revision != enrollmentRevision || !alias.equals(requireActiveAlias())) {
                throw new GeneralSecurityException("System-auth enrollment changed during preparation");
            }
            for (Map.Entry<String, String> entry : previous.entrySet()) {
                if (!java.util.Objects.equals(entry.getValue(), preferences.getString(entry.getKey(), null))) {
                    throw new GeneralSecurityException("Signer enrollment changed during preparation");
                }
            }
            if (staged.isEmpty()) return;
            enrollmentRevision++;
            commitRecords(preferences, previous, staged);
        }
    }

    // A failed first install must leave no alias pointing at the discarded key.
    static void commitDomainRecords(SharedPreferences preferences, String alias) throws IOException {
        Map<String, String> previous = new LinkedHashMap<>();
        Map<String, String> staged = new LinkedHashMap<>();
        previous.put(ACTIVE_ALIAS, preferences.getString(ACTIVE_ALIAS, null));
        staged.put(ACTIVE_ALIAS, alias);
        for (String key : preferences.getAll().keySet()) {
            if (key.startsWith(SIGNER_PREFIX)) {
                previous.put(key, preferences.getString(key, null));
                staged.put(key, null);
            }
        }
        commitRecords(preferences, previous, staged);
    }

    /** Called with the preference monitor held and only after the snapshot has been validated. */
    static void commitRecords(SharedPreferences preferences, Map<String, String> previous,
            Map<String, String> staged) throws IOException {
        SharedPreferences.Editor editor = preferences.edit();
        staged.forEach((key, value) -> {
            if (value == null) editor.remove(key);
            else editor.putString(key, value);
        });
        if (editor.commit()) return;

        // A failed disk write may still update the in-process preference map.
        SharedPreferences.Editor restore = preferences.edit();
        for (String key : staged.keySet()) {
            String old = previous.get(key);
            if (old == null) restore.remove(key);
            else restore.putString(key, old);
        }
        if (!restore.commit()) throw new IOException("Unable to restore enrollment on disk");
        throw new IOException("Unable to persist Fresnica enrollment records");
    }

    /** Existing single-signer API retains its replacement semantics. */
    public void enrollSigner(String signerId, String envelopeJson, byte[] unlockKey)
            throws GeneralSecurityException, IOException {
        synchronized (preferences) {
            if (unlockKey == null || unlockKey.length != UNLOCK_KEY_BYTES) {
                throw new GeneralSecurityException("WalletUnlockKey must be exactly 32 bytes");
            }
            String alias = requireActiveAlias();
            byte[] ciphertext = encryptWithPublicKey(alias, unlockKey);
            try {
                StoredRecord record = new StoredRecord(alias, envelopeDigest(envelopeJson), ciphertext);
                enrollmentRevision++;
                if (!preferences.edit().putString(recordKey(signerId), record.encode()).commit()) {
                    throw new IOException("Unable to persist wrapped Fresnica WalletUnlockKey");
                }
            } finally {
                Arrays.fill(ciphertext, (byte) 0);
            }
        }
    }

    /** Begins one biometric-gated private-key unwrap for an enrolled signer. */
    public UnlockSession beginUnlock(String signerId, String envelopeJson)
            throws GeneralSecurityException, IOException {
        synchronized (preferences) {
            String activeAlias = requireActiveAlias();
            StoredRecord record = requireRecord(signerId);
            if (!activeAlias.equals(record.alias) || !record.envelopeDigest.equals(envelopeDigest(envelopeJson))) {
                throw new GeneralSecurityException("Stored WalletUnlockKey belongs to a stale system-auth domain or protected envelope");
            }
            return new UnlockSession(signerId, decryptCipher(activeAlias), record);
        }
    }

    /** Returns the 32-byte key after the authenticated private-key operation succeeds. */
    public byte[] finishUnlock(UnlockSession session) throws GeneralSecurityException, IOException {
        synchronized (preferences) {
            byte[] clear = session.cipher.doFinal(session.record.ciphertext);
            boolean accepted = false;
            try {
                if (!requireActiveAlias().equals(session.record.alias) ||
                        !session.record.encode().equals(preferences.getString(recordKey(session.signerId), null))) {
                    throw new GeneralSecurityException("Fresnica enrollment changed during authentication");
                }
                if (clear.length != UNLOCK_KEY_BYTES) {
                    throw new GeneralSecurityException("Stored WalletUnlockKey has an invalid length");
                }
                accepted = true;
                return clear;
            } finally {
                if (!accepted) Arrays.fill(clear, (byte) 0);
            }
        }
    }

    /** A durable identity for the exact, currently enrolled set; never exposes Keystore records. */
    public String reviewedEnrollmentReceipt(Map<String, String> signers)
            throws GeneralSecurityException, IOException {
        synchronized (preferences) {
            if (signers.isEmpty()) throw new GeneralSecurityException("Signer enrollment is empty");
            String alias = requireActiveAlias();
            Map<String, String> matchingRecords = new TreeMap<>();
            for (Map.Entry<String, String> signer : signers.entrySet()) {
                String signerKey = recordKey(signer.getKey());
                String encoded = preferences.getString(signerKey, null);
                StoredRecord enrolled = decodeRecord(encoded);
                if (enrolled == null || !alias.equals(enrolled.alias) ||
                        !envelopeDigest(signer.getValue()).equals(enrolled.envelopeDigest)) {
                    return null;
                }
                matchingRecords.put(signerKey, encoded);
            }
            return computeReviewedEnrollmentReceipt(alias, matchingRecords);
        }
    }

    static String computeReviewedEnrollmentReceipt(String alias, Map<String, String> matchingRecords)
            throws GeneralSecurityException {
        MessageDigest digest = MessageDigest.getInstance("SHA-256");
        addReceiptField(digest, "fresnica-android-reviewed-enrollment-v1");
        addReceiptField(digest, alias);
        for (Map.Entry<String, String> record : new TreeMap<>(matchingRecords).entrySet()) {
            addReceiptField(digest, record.getKey());
            addReceiptField(digest, record.getValue());
        }
        char[] hex = "0123456789abcdef".toCharArray();
        StringBuilder receipt = new StringBuilder(64);
        for (byte value : digest.digest()) {
            receipt.append(hex[(value & 0xff) >>> 4]).append(hex[value & 0xf]);
        }
        return receipt.toString();
    }

    private static void addReceiptField(MessageDigest digest, String field) {
        byte[] bytes = field.getBytes(StandardCharsets.UTF_8);
        int length = bytes.length;
        digest.update(new byte[]{(byte) (length >>> 24), (byte) (length >>> 16), (byte) (length >>> 8), (byte) length});
        digest.update(bytes);
    }

    public boolean isEnrolled(String signerId, String envelopeJson) {
        synchronized (preferences) {
            try {
                String alias = activeAlias();
                if (alias == null || !keyStore().containsAlias(alias)) return false;
                StoredRecord record = decodeRecord(preferences.getString(recordKey(signerId), null));
                return record != null && alias.equals(record.alias) &&
                        record.envelopeDigest.equals(envelopeDigest(envelopeJson));
            } catch (Exception ignored) {
                return false;
            }
        }
    }

    public void deleteSigner(String signerId) throws GeneralSecurityException, IOException {
        synchronized (preferences) {
            enrollmentRevision++;
            if (!preferences.edit().remove(recordKey(signerId)).commit()) {
                throw new IOException("Unable to remove wrapped Fresnica WalletUnlockKey");
            }
        }
    }

    /** Deletes the device domain and all per-signer wrapped keys. */
    public void deleteDomain() throws GeneralSecurityException, IOException {
        synchronized (preferences) {
            String alias = activeAlias();
            enrollmentRevision++;
            if (!preferences.edit().clear().commit()) {
                throw new IOException("Unable to remove Fresnica system-auth domain metadata");
            }
            if (alias != null) deleteAlias(alias);
        }
    }

    private void generateUserAuthKeyPair(String alias) throws GeneralSecurityException {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            try {
                generateKeyPair(alias, true);
                return;
            } catch (ProviderException strongBoxUnavailable) {
                deleteAliasQuietly(alias);
            }
        }
        generateKeyPair(alias, false);
    }

    private void generateKeyPair(String alias, boolean strongBox) throws GeneralSecurityException {
        KeyPairGenerator generator = KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_RSA, KEYSTORE);
        KeyGenParameterSpec.Builder builder = new KeyGenParameterSpec.Builder(
                alias,
                KeyProperties.PURPOSE_DECRYPT)
                .setKeySize(RSA_KEY_BITS)
                .setDigests(KeyProperties.DIGEST_SHA256, KeyProperties.DIGEST_SHA1)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_RSA_OAEP)
                .setUserAuthenticationRequired(true)
                .setInvalidatedByBiometricEnrollment(true);

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            builder.setUserAuthenticationParameters(0, KeyProperties.AUTH_BIOMETRIC_STRONG);
        } else {
            builder.setUserAuthenticationValidityDurationSeconds(-1);
        }
        if (strongBox && Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            builder.setIsStrongBoxBacked(true);
        }
        generator.initialize(builder.build());
        generator.generateKeyPair();
    }

    private byte[] encryptWithPublicKey(String alias, byte[] clear)
            throws GeneralSecurityException, IOException {
        KeyStore store = keyStore();
        java.security.cert.Certificate certificate = store.getCertificate(alias);
        if (certificate == null) {
            throw new GeneralSecurityException("System-auth domain public key is missing");
        }
        byte[] encoded = certificate.getPublicKey().getEncoded();
        PublicKey publicKey = KeyFactory.getInstance("RSA")
                .generatePublic(new X509EncodedKeySpec(encoded));
        Cipher cipher = Cipher.getInstance(TRANSFORMATION);
        cipher.init(Cipher.ENCRYPT_MODE, publicKey, OAEP_PARAMETERS);
        return cipher.doFinal(clear);
    }

    private Cipher decryptCipher(String alias) throws GeneralSecurityException, IOException {
        PrivateKey privateKey = (PrivateKey) keyStore().getKey(alias, null);
        if (privateKey == null) {
            throw new GeneralSecurityException("System-auth domain private key is missing");
        }
        Cipher cipher = Cipher.getInstance(TRANSFORMATION);
        cipher.init(Cipher.DECRYPT_MODE, privateKey, OAEP_PARAMETERS);
        return cipher;
    }

    private String requireActiveAlias() throws GeneralSecurityException, IOException {
        String alias = activeAlias();
        if (alias == null || !keyStore().containsAlias(alias)) {
            throw new GeneralSecurityException("No Fresnica system-auth domain exists");
        }
        return alias;
    }

    private String activeAlias() {
        String alias = preferences.getString(ACTIVE_ALIAS, null);
        return alias == null || alias.trim().isEmpty() ? null : alias;
    }

    private StoredRecord requireRecord(String signerId) throws GeneralSecurityException {
        StoredRecord record = decodeRecord(preferences.getString(recordKey(signerId), null));
        if (record == null) {
            throw new GeneralSecurityException("No wrapped WalletUnlockKey exists for this signer");
        }
        return record;
    }

    private void deleteAliasQuietly(String alias) {
        try {
            deleteAlias(alias);
        } catch (Exception ignored) {
        }
    }

    private void deleteAlias(String alias) throws GeneralSecurityException, IOException {
        KeyStore store = keyStore();
        if (store.containsAlias(alias)) store.deleteEntry(alias);
    }

    private static KeyStore keyStore() throws GeneralSecurityException, IOException {
        KeyStore store = KeyStore.getInstance(KEYSTORE);
        store.load(null);
        return store;
    }

    private static String recordKey(String signerId) throws GeneralSecurityException {
        return SIGNER_PREFIX + signerDigest(signerId);
    }

    private static String signerDigest(String signerId) throws GeneralSecurityException {
        if (signerId == null || signerId.trim().isEmpty()) {
            throw new GeneralSecurityException("signerId must not be empty");
        }
        return digest(signerId);
    }

    private static String envelopeDigest(String envelopeJson) throws GeneralSecurityException {
        return digest(envelopeJson);
    }

    private static String digest(String value) throws GeneralSecurityException {
        byte[] hash = MessageDigest.getInstance("SHA-256")
                .digest(value.getBytes(StandardCharsets.UTF_8));
        StringBuilder text = new StringBuilder(hash.length * 2);
        for (byte item : hash) text.append(String.format("%02x", item & 0xff));
        Arrays.fill(hash, (byte) 0);
        return text.toString();
    }

    private static StoredRecord decodeRecord(String encoded) {
        if (encoded == null) return null;
        String[] fields = encoded.split("\\|", -1);
        if (fields.length != 3 || fields[0].isEmpty() || fields[1].length() != 64) return null;
        try {
            return new StoredRecord(fields[0], fields[1], Base64.decode(fields[2], Base64.NO_WRAP));
        } catch (IllegalArgumentException ignored) {
            return null;
        }
    }

    public static final class DomainEnrollmentSession {
        private final String alias;
        private final Cipher cipher;
        private byte[] ciphertext;
        private byte[] challenge;

        private DomainEnrollmentSession(String alias, Cipher cipher, byte[] ciphertext, byte[] challenge) {
            this.alias = alias;
            this.cipher = cipher;
            this.ciphertext = ciphertext;
            this.challenge = challenge;
        }

        public Cipher getCipher() { return cipher; }

        private void clear() {
            Arrays.fill(ciphertext, (byte) 0);
            Arrays.fill(challenge, (byte) 0);
            ciphertext = new byte[0];
            challenge = new byte[0];
        }
    }

    public static final class UnlockSession {
        private final String signerId;
        private final Cipher cipher;
        private final StoredRecord record;

        private UnlockSession(String signerId, Cipher cipher, StoredRecord record) {
            this.signerId = signerId;
            this.cipher = cipher;
            this.record = record;
        }

        public Cipher getCipher() { return cipher; }
        public String getSignerId() { return signerId; }
    }

    private static final class StoredRecord {
        private final String alias;
        private final byte[] ciphertext;

        private final String envelopeDigest;

        private StoredRecord(String alias, String envelopeDigest, byte[] ciphertext) {
            this.alias = alias;
            this.envelopeDigest = envelopeDigest;
            this.ciphertext = ciphertext;
        }

        private String encode() {
            return alias + "|" + envelopeDigest + "|" + Base64.encodeToString(ciphertext, Base64.NO_WRAP);
        }
    }
}
