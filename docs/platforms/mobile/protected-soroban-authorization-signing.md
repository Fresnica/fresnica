# Protected Soroban Authorization Entry Signing

Maturity: **Normative**

Contract ID: `fresnica-protected-soroban-authorization-signing-v2`

Native SDK and React Native adapter source `0.5.0` (Native Binding API 5) implement this contract. Published `native-sdk-v0.4.0` and adapter `0.4.0` implement v1, which requires a fresh wallet passphrase for every entry.

## Scope and entry point

This is a separate signing domain from transaction-envelope signing and SEP-53 message signing. It uses the existing Core Ed25519 Soroban authorization signer, not a generic hash signer.

The Mobile adapter exposes two methods on `FresnicaCore`:

```text
signSorobanAuthorizationXdrWithSystemAuth(
  envelopeJson,
  expectedSignerPublicKey,
  authorizationEntryXdrBase64,
  networkPassphrase,
  reason
) -> signedAuthorizationEntryXdrBase64

signSorobanAuthorizationXdrWithPasscode(
  envelopeJson,
  appPasscode,
  expectedSignerPublicKey,
  authorizationEntryXdrBase64,
  networkPassphrase
) -> signedAuthorizationEntryXdrBase64
```

The Swift `FresnicaSignerAuthorization.signSorobanAuthorizationXdrWithSystemAuth` method accepts and returns XDR bytes. On Android, call `FresnicaSignerAuthorization.beginSystemAuthSorobanAuthorizationSign` with the reviewed XDR bytes, authorize the session's cipher with `BiometricPrompt`, and use `finishSystemAuthSign` to get the signed entry bytes or `cancelSystemAuthSign` to discard the session. Both platform facades use the existing signer enrollment and release the `WalletUnlockKey` for one native signing operation. The passcode method remains available in the Kotlin and Swift `FresnicaSdkApi` and also accepts and returns entry XDR bytes. The Mobile adapter returns only the signed entry.

Both paths require a complete `SorobanAuthorizationEntry` with a direct Classic G-account `AddressV2` credential and a standard signature payload (void or signature vector). Mobile rejects a legacy `Address` request before prompting and asks the dapp for a new `AddressV2` entry. Source-account authorization is satisfied by the transaction signing flow. C-address credentials, delegated credentials and custom signature payloads require their own provider contract.

## Binding and review

Mobile must review the exact entry, selected network, credential account, signer, full authorized invocation tree (including contract/function/arguments and sub-invocations), nonce and signature expiration ledger before prompting for authorization. Reject requests that cannot be reviewed or whose authorization is expired. Any change requires a new review. Do not replace the nonce, expiry, address or invocation after approval.

Core verifies that the decrypted protected signer matches `expectedSignerPublicKey`. The credential G-account and signer key may differ only when Ledger Authorization proves that signer is authorized for the credential account on the selected network. The SDK has no ledger or session state and does not prove account authority or threshold completion. Mobile must resolve this authority before signing, not rely on a dapp's claimed account.

The explicit, non-blank network passphrase is part of the signed payload. `AddressV2` binds the credential address, network, nonce, expiration ledger and invocation tree. Mobile must verify that the credential address matches the selected account and preserve it in the signed entry.

Signing appends the signer's standard Ed25519 signature value and preserves the credential kind, account, nonce, expiration, invocation tree and existing signature values. Duplicate signatures and unsupported signature payloads are rejected. One signature is not proof of complete authorization.

A detached authorization approval is not permission to sign a later transaction. A Mobile flow that signs a final transaction must independently review it under [Protected Software Transaction Signing](protected-software-signing.md).

## Mobile request ownership

The requesting dapp origin, page/session and request identity are Mobile-owned. Bind them to the selected account, network and exact reviewed entry; cancel on invalidated origin/session or changed request. Return the signed entry only to the original authorized request context. Do not broadcast a transaction or disclose the signed entry to another page as a side effect of this operation.

Mobile supplies a localized `reason` for the biometric prompt that describes the detached signing action. The dapp does not choose the prompt text.

Require fresh authorization for each independently approved entry. If the exact protected signer envelope is registered for [system authentication](system-auth.md), one successful Face ID, Touch ID or strong Android biometric operation authorizes that entry without entering the wallet passphrase. Use the wallet passphrase method when system auth is unavailable before signing or when the user explicitly selects it. During an attempt, follow the [system-auth error contract](system-auth.md#passcode-signing-fallback). A lockout permits a fresh wallet passphrase for the same reviewed entry, and cancellation ends the attempt. Never persist the passphrase, unlock key or raw signing material in application state or logs. Mobile must not reconstruct the signing preimage, generate its own signature, or insert signatures itself.

## Errors and verification

Both methods report `invalid-authorization` for legacy `Address`, other unsupported credentials, malformed entry XDR, unsupported signature payloads and duplicate signatures. Other stable codes include `invalid-input` (including malformed or empty base64 at the bridge and a blank network), `invalid-passcode`, `invalid-protected-data`, `identity-mismatch` and `core-error`. The system-auth method uses the Mobile system-auth error mapping, including `system-auth-locked-out`, `user-cancel`, `system-auth-not-enrolled` and `system-auth-unavailable`. Keep the selected signer and network bound to the approved request across any passphrase fallback.

The shared signing-only fixture is [soroban-authorization-signing-v1.json](../../../spec/test-vectors/soroban-authorization-signing-v1.json). Core and Native tests verify the same exact signed XDR and network/identity binding for both unlock paths. Android and iOS runtime tests must pass against the packaged SDK before release. On a physical device for each platform, verify successful biometric signing, cancellation without a signature, passphrase fallback and re-enrollment after wallet passphrase rotation. The adapter compatibility manifest records this contract ID. The fixture uses a public test key and must not be used for submission or production credentials.
