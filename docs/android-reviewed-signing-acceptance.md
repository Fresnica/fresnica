# Android reviewed-signing candidate acceptance

This branch is an Android source candidate, not a released 0.5.2 artifact. Do not reuse
the 0.5.2 release digests or turn on the wallet qualification flag. The existing
single-signer/unlock and Apple API contracts are unchanged.

## Native contract under test

- `registerSignersSystemAuth` verifies all supplied signer/envelope pairs and stages
  wrapped keys before changing any row. Exact existing registrations are preserved.
  A stale snapshot never commits; an unsuccessful persistence attempt restores the
  affected rows in the process map. Reviewed signing does not create or replace the
  device domain when the existing domain is unavailable.
- `signReviewedTransactionWithSystemAuth` owns one exact request and one SDK session.
  A deliberate cancel, Activity pause/destroy, or bridge invalidation retires it.
  Prompt success may consume the session only while its owner is resumed and active.
  Once signing has begun after valid authorization, a later cancellation cannot
  undo that cryptographic operation. The wallet must still discard a retired result
  and never submit it.

## Release gate

With a separately signed test app and new unfunded test accounts, no existing
wallet data and no broadcaster:

1. Verify the exact rebuilt SDK/adapter pair and compatibility metadata.
   Keep entitlement and feature qualification off for all other builds.
2. Confirm multi-signer success and failure through the candidate wallet; reopening
   after failure must preserve prior exact registrations and show no new partial
   enrollment. The JVM storage test uses only fake preference records, does not
   exercise Android Keystore or actual persistence.
3. Verify native system Cancel, leaving the foreground (including Recents), and
   Activity destruction during the prompt. Observe no native completion and no
   fallback after cancellation, then confirm one deliberate fresh attempt works.
   Verify actual device lockout separately.
4. Verify consent retirement after signer/envelope changes, passphrase rotation,
   biometric re-enrollment, and a retired transaction review. Do not certify the
   feature based on the standalone fingerprint lab or JS tests alone.

Host test:
`bash scripts/test-android-enrollment-commit.sh "$ANDROID_HOME/platforms/android-36/android.jar"`
