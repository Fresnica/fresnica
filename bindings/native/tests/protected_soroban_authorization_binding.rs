use base64::{engine::general_purpose::STANDARD, Engine as _};
use fresnica_native_sdk::{FresnicaSdkApi, NativeSdkErrorCode};
use serde_json::Value;

#[test]
fn detached_authorization_signing_preserves_the_shared_vector_and_error_domains() {
    let vector: Value = serde_json::from_str(include_str!(
        "../../../spec/test-vectors/soroban-authorization-signing-v1.json"
    ))
    .unwrap();
    let case = &vector["cases"][0];
    let field = |name: &str| case[name].as_str().unwrap().to_owned();
    let api = FresnicaSdkApi::new();
    let public_key = field("public_key");
    let network = field("network_passphrase");
    let passcode = "test-passcode";
    let protected = api
        .protect_secret(
            field("secret"),
            passcode.to_owned(),
            Some(public_key.clone()),
        )
        .unwrap();
    let unsigned = STANDARD.decode(field("unsigned_entry_xdr_base64")).unwrap();
    let expected = STANDARD.decode(field("signed_entry_xdr_base64")).unwrap();
    let sign = |pass: &str, signer: &str, entry: Vec<u8>, net: &str| {
        api.sign_soroban_authorization_xdr_with_passcode(
            protected.envelope_json.clone(),
            pass.to_owned(),
            signer.to_owned(),
            entry,
            net.to_owned(),
        )
    };
    let unlock_key = api
        .derive_unlock_key(
            protected.envelope_json.clone(),
            passcode.to_owned(),
            public_key.clone(),
        )
        .unwrap();
    let sign_with_unlock_key = |key: Vec<u8>, signer: &str, entry: Vec<u8>, net: &str| {
        api.sign_soroban_authorization_xdr(
            protected.envelope_json.clone(),
            key,
            signer.to_owned(),
            entry,
            net.to_owned(),
        )
    };

    let signed = sign(passcode, &public_key, unsigned.clone(), &network).unwrap();
    assert_eq!(signed, expected);
    assert_eq!(
        sign_with_unlock_key(unlock_key.clone(), &public_key, unsigned.clone(), &network).unwrap(),
        expected
    );
    // The two address credential variants share an XDR payload layout.
    let mut legacy = unsigned.clone();
    assert_eq!(&legacy[..4], &2_i32.to_be_bytes());
    legacy[..4].copy_from_slice(&1_i32.to_be_bytes());
    let error = sign("wrong-passcode", &public_key, legacy.clone(), &network).unwrap_err();
    assert_eq!(error.code(), NativeSdkErrorCode::InvalidAuthorization);
    assert!(error.message().contains("AddressV2"));
    assert_eq!(
        sign_with_unlock_key(unlock_key.clone(), &public_key, legacy, &network)
            .unwrap_err()
            .code(),
        NativeSdkErrorCode::InvalidAuthorization
    );
    let wrong_network = "Public Global Stellar Network ; September 2015";
    let signed_on_wrong_network =
        sign(passcode, &public_key, unsigned.clone(), wrong_network).unwrap();
    assert_ne!(signed_on_wrong_network, expected);
    assert_eq!(
        sign_with_unlock_key(
            unlock_key.clone(),
            &public_key,
            unsigned.clone(),
            wrong_network
        )
        .unwrap(),
        signed_on_wrong_network
    );
    assert_eq!(
        sign_with_unlock_key(
            unlock_key.clone(),
            "GAXUGZINCMWFE5WPBMF4H75RYIH522TEGLZHGI7QXRDNGLEUFZJ4RWNY",
            unsigned.clone(),
            &network,
        )
        .unwrap_err()
        .code(),
        NativeSdkErrorCode::IdentityMismatch
    );
    assert_eq!(
        sign_with_unlock_key(vec![0; 31], &public_key, unsigned.clone(), &network)
            .unwrap_err()
            .code(),
        NativeSdkErrorCode::InvalidUnlockKey
    );
    assert_eq!(
        sign_with_unlock_key(unlock_key.clone(), &public_key, unsigned.clone(), " ")
            .unwrap_err()
            .code(),
        NativeSdkErrorCode::InvalidInput
    );
    assert_eq!(
        sign_with_unlock_key(unlock_key, &public_key, signed.clone(), &network)
            .unwrap_err()
            .code(),
        NativeSdkErrorCode::InvalidAuthorization
    );
    assert_eq!(
        sign("wrong-passcode", &public_key, unsigned.clone(), &network)
            .unwrap_err()
            .code(),
        NativeSdkErrorCode::InvalidPasscode
    );
    assert_eq!(
        sign(
            passcode,
            "GAXUGZINCMWFE5WPBMF4H75RYIH522TEGLZHGI7QXRDNGLEUFZJ4RWNY",
            unsigned.clone(),
            &network,
        )
        .unwrap_err()
        .code(),
        NativeSdkErrorCode::IdentityMismatch
    );
    assert_eq!(
        sign(passcode, &public_key, unsigned, " ")
            .unwrap_err()
            .code(),
        NativeSdkErrorCode::InvalidInput
    );
    assert_eq!(
        sign(passcode, &public_key, vec![1, 2, 3], &network)
            .unwrap_err()
            .code(),
        NativeSdkErrorCode::InvalidAuthorization
    );
    assert_eq!(
        sign(passcode, &public_key, signed, &network)
            .unwrap_err()
            .code(),
        NativeSdkErrorCode::InvalidAuthorization
    );
}
