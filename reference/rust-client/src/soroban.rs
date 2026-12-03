use std::collections::BTreeMap;
use std::str::FromStr;
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use fresnica_sdk::{FresnicaSdk, SdkErrorCode};
use stellar_rpc_client::SimulateTransactionResponse;
use stellar_strkey::{ed25519::PublicKey as StrkeyPublicKey, Contract as StrkeyContract};
use stellar_xdr::{
    ContractId, Hash, HashIdPreimage, HostFunction, InvokeContractArgs, InvokeHostFunctionOp,
    Limits, OperationBody, PublicKey, ReadXdr, ScAddress, ScSymbol, ScVal,
    SorobanAddressCredentials, SorobanAuthorizationEntry, SorobanAuthorizedFunction,
    SorobanAuthorizedInvocation, SorobanCredentials, TransactionEnvelope, TransactionExt, Uint256,
    VecM, WriteXdr,
};

use crate::ledger_authorization::load_classic_ledger_authorization_plan;
use crate::rpc_gateway::{RpcGateway, RpcSubmissionError, RpcTransactionStatus};
use crate::signing_coordination::{
    sign_with_ed25519_providers, ExternalEd25519SigningProvider, LOCAL_SOFTWARE_PASSPHRASE_REQUIRED,
};
use crate::system_auth::{system_auth_slot, SystemAuthRelease, SystemAuthUnlockProvider};
use crate::transaction::{
    build_single_operation_envelope, ensure_transaction_not_expired, network_passphrase,
    resolve_network_wallet, transaction_hash_bytes, transaction_xdr_bytes, PendingTransactionStore,
};
use crate::{HorizonGateway, TransactionSubmission, WalletRecord, WalletStorage};

const DEFAULT_AUTHORIZATION_LIFETIME_LEDGERS: u32 = 100;
const READ_ONLY_SIMULATION_ACCOUNT: &str =
    "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF";
const SUBMISSION_POLL_ATTEMPTS: usize = 30;
const SUBMISSION_POLL_DELAY: Duration = Duration::from_secs(1);
const XDR_DEPTH_LIMIT: u32 = 500;

#[derive(Clone, Debug, PartialEq)]
pub struct SorobanInvokeRequest {
    pub wallet: Option<String>,
    pub contract_id: String,
    pub function_name: String,
    pub args: Vec<ScVal>,
    pub inclusion_fee_stroops: Option<u32>,
    pub authorization_lifetime_ledgers: u32,
}

impl SorobanInvokeRequest {
    pub fn new(
        contract_id: impl Into<String>,
        function_name: impl Into<String>,
        args: Vec<ScVal>,
    ) -> Self {
        Self {
            wallet: None,
            contract_id: contract_id.into(),
            function_name: function_name.into(),
            args,
            inclusion_fee_stroops: None,
            authorization_lifetime_ledgers: DEFAULT_AUTHORIZATION_LIFETIME_LEDGERS,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetachedTokenTransferAuthorizationRequest {
    pub wallet: Option<String>,
    pub token_contract_id: String,
    pub destination: String,
    pub amount: i128,
    pub authorization_preimage_xdr: Vec<u8>,
}

impl DetachedTokenTransferAuthorizationRequest {
    pub fn new(
        token_contract_id: impl Into<String>,
        destination: impl Into<String>,
        amount: i128,
        authorization_preimage_xdr: Vec<u8>,
    ) -> Self {
        Self {
            wallet: None,
            token_contract_id: token_contract_id.into(),
            destination: destination.into(),
            amount,
            authorization_preimage_xdr,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetachedTokenTransferAuthorizationReview {
    pub network: String,
    pub wallet_name: String,
    pub authorizer: String,
    pub credential_type: String,
    pub token_contract_id: String,
    pub destination: String,
    pub amount: i128,
    pub nonce: i64,
    pub signature_expiration_ledger: u32,
}

#[derive(Clone, Debug)]
pub struct PreparedDetachedTokenTransferAuthorization {
    pub review: DetachedTokenTransferAuthorizationReview,
    entry: SorobanAuthorizationEntry,
    unsigned_entry_xdr: Vec<u8>,
    authorization_preimage_xdr: Vec<u8>,
}

impl PreparedDetachedTokenTransferAuthorization {
    pub fn assert_review_binding(&self) -> Result<(), String> {
        let current_xdr = authorization_entry_xdr(&self.entry)?;
        if current_xdr != self.unsigned_entry_xdr {
            return Err(
                "Soroban authorization changed after review; prepare and review it again"
                    .to_owned(),
            );
        }
        let prepared = FresnicaSdk::new()
            .prepare_soroban_authorization_signing(
                current_xdr,
                network_passphrase(&self.review.network)?.to_owned(),
            )
            .map_err(|error| format!("Unable to validate Soroban authorization: {error}"))?;
        if prepared.authorization_preimage_xdr != self.authorization_preimage_xdr {
            return Err(
                "Soroban authorization preimage does not match the reviewed network and authorizer"
                    .to_owned(),
            );
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SorobanInvocationReview {
    pub contract_id: String,
    pub function_name: String,
    pub arguments: Vec<ScVal>,
    pub sub_invocations: Vec<SorobanInvocationReview>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SorobanAuthorizationReview {
    pub authorizer: String,
    pub credential_type: String,
    pub nonce: Option<i64>,
    pub signature_expiration_ledger: Option<u32>,
    pub invocation: SorobanInvocationReview,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SorobanReview {
    pub wallet_name: String,
    pub fee_payer: String,
    pub operation_source: String,
    pub contract_id: String,
    pub function_name: String,
    pub argument_count: usize,
    pub authorizers: Vec<String>,
    pub credential_types: Vec<String>,
    pub auth_entry_count: usize,
    pub authorizations: Vec<SorobanAuthorizationReview>,
    pub total_fee_stroops: u32,
    pub resource_fee_stroops: i64,
    pub inclusion_fee_stroops: u32,
    pub min_resource_fee_stroops: u64,
    pub simulation_ledger: u32,
    pub authorization_expiration_ledger: Option<u32>,
    pub network: String,
    pub transaction_hash: String,
}

#[derive(Clone, Debug)]
pub struct PreparedSorobanTransaction {
    pub envelope: TransactionEnvelope,
    pub review: SorobanReview,
    reviewed_envelope_xdr: Vec<u8>,
    reviewed_transaction_hash: [u8; 32],
    requires_authorization_approval: bool,
    authorization_approved: bool,
    authorized_envelope_xdr: Option<Vec<u8>>,
    authorized_transaction_hash: Option<[u8; 32]>,
    envelope_signing_complete: bool,
}

impl PreparedSorobanTransaction {
    pub fn signing_transaction_hash(&self) -> [u8; 32] {
        self.authorized_transaction_hash
            .unwrap_or(self.reviewed_transaction_hash)
    }

    pub fn signing_transaction_hash_hex(&self) -> String {
        hex(&self.signing_transaction_hash())
    }

    pub fn requires_authorization_approval(&self) -> bool {
        self.requires_authorization_approval
    }

    /// Record approval of the exact transaction and authorization trees the user reviewed.
    pub fn approve_authorizations(
        &mut self,
        reviewed_transaction_hash: &str,
        reviewed_authorizations: &[SorobanAuthorizationReview],
    ) -> Result<(), String> {
        self.assert_review_binding()?;
        if reviewed_transaction_hash != hex(&self.reviewed_transaction_hash)
            || reviewed_authorizations != self.review.authorizations
        {
            return Err(
                "Soroban approval does not match the reviewed transaction and authorizations"
                    .to_owned(),
            );
        }
        self.authorization_approved = true;
        Ok(())
    }

    pub fn assert_review_binding(&self) -> Result<(), String> {
        let current_xdr = transaction_xdr_bytes(&self.envelope)?;
        let current_hash = transaction_hash_bytes(&self.envelope, &self.review.network)?;
        let expected_xdr = self
            .authorized_envelope_xdr
            .as_ref()
            .unwrap_or(&self.reviewed_envelope_xdr);
        if &current_xdr != expected_xdr || current_hash != self.signing_transaction_hash() {
            return Err(
                "Soroban transaction changed after review; prepare and review it again".to_owned(),
            );
        }
        let TransactionEnvelope::Tx(envelope) = &self.envelope else {
            return Err("Soroban v1 requires a TransactionEnvelope v1".to_owned());
        };
        let source = operation_source_string(envelope)?;
        if review_authorizations(invoke_auth_entries(&self.envelope)?, &source)?
            != self.review.authorizations
        {
            return Err("Soroban authorization tree changed after review".to_owned());
        }
        Ok(())
    }

    pub fn assert_submit_binding(&self) -> Result<(), String> {
        let current_hash = transaction_hash_bytes(&self.envelope, &self.review.network)?;
        if current_hash != self.signing_transaction_hash() {
            return Err(
                "Soroban transaction changed after signing; prepare and review it again".to_owned(),
            );
        }
        Ok(())
    }

    fn bind_authorized_envelope(&mut self) -> Result<(), String> {
        self.authorized_envelope_xdr = Some(transaction_xdr_bytes(&self.envelope)?);
        self.authorized_transaction_hash = Some(transaction_hash_bytes(
            &self.envelope,
            &self.review.network,
        )?);
        Ok(())
    }
}

pub async fn prepare_soroban_invoke(
    storage: &WalletStorage,
    rpc: &RpcGateway,
    request: SorobanInvokeRequest,
) -> Result<PreparedSorobanTransaction, String> {
    if request.authorization_lifetime_ledgers == 0 {
        return Err("Soroban authorization lifetime must be at least one ledger".to_owned());
    }
    rpc.verify_network().await?;
    let wallet = resolve_network_wallet(storage, rpc.network(), request.wallet.as_deref())?;
    reconcile_pending_soroban(storage, rpc, &wallet).await?;

    let sequence = rpc.account_sequence(&wallet.address).await?;
    let inclusion_fee = match request.inclusion_fee_stroops {
        Some(fee) if fee >= 100 => fee,
        Some(_) => return Err("Soroban inclusion fee must be at least 100 stroops".to_owned()),
        None => rpc.default_soroban_inclusion_fee().await?,
    };
    let candidate = build_candidate_for_source(&wallet.address, &request, sequence, inclusion_fee)?;
    let simulation = rpc.simulate_transaction(&candidate).await?;
    assemble_reviewed_transaction(wallet.name, rpc.network(), &request, candidate, simulation)
}

pub(crate) async fn simulate_soroban_invoke(
    rpc: &RpcGateway,
    request: &SorobanInvokeRequest,
) -> Result<SimulateTransactionResponse, String> {
    rpc.verify_network().await?;
    let candidate = build_candidate_for_source(READ_ONLY_SIMULATION_ACCOUNT, request, 0, 100)?;
    rpc.simulate_transaction(&candidate).await
}

pub(crate) fn validate_soroban_simulation(
    simulation: &SimulateTransactionResponse,
) -> Result<(), String> {
    if let Some(error) = simulation.error.as_deref() {
        return Err(format!("Soroban transaction simulation failed: {error}"));
    }
    if simulation.restore_preamble.is_some() {
        return Err(
            "Soroban transaction requires an explicit footprint restore before review".to_owned(),
        );
    }
    if simulation.results.len() != 1 {
        return Err(format!(
            "Soroban simulation returned {} host-function results; expected one",
            simulation.results.len()
        ));
    }
    Ok(())
}

pub fn prepare_detached_token_transfer_authorization(
    storage: &WalletStorage,
    network: &str,
    request: DetachedTokenTransferAuthorizationRequest,
) -> Result<PreparedDetachedTokenTransferAuthorization, String> {
    if request.amount <= 0 {
        return Err("detached token transfer amount must be positive".to_owned());
    }
    let wallet = resolve_network_wallet(storage, network, request.wallet.as_deref())?;
    let wallet_address = classic_account_sc_address(&wallet.address)?;
    let preimage = HashIdPreimage::from_xdr(
        &request.authorization_preimage_xdr,
        Limits::depth(XDR_DEPTH_LIMIT),
    )
    .map_err(|error| format!("invalid Soroban authorization preimage XDR: {error}"))?;
    let (credential_type, nonce, signature_expiration_ledger, invocation, credentials) =
        match preimage {
            HashIdPreimage::SorobanAuthorization(value) => (
                "address",
                value.nonce,
                value.signature_expiration_ledger,
                value.invocation,
                SorobanCredentials::Address(SorobanAddressCredentials {
                    address: wallet_address.clone(),
                    nonce: value.nonce,
                    signature_expiration_ledger: value.signature_expiration_ledger,
                    signature: ScVal::Void,
                }),
            ),
            HashIdPreimage::SorobanAuthorizationWithAddress(value) => {
                if value.address != wallet_address {
                    return Err(
                        "Soroban authorization preimage authorizer does not match selected wallet"
                            .to_owned(),
                    );
                }
                (
                    "address-v2",
                    value.nonce,
                    value.signature_expiration_ledger,
                    value.invocation,
                    SorobanCredentials::AddressV2(SorobanAddressCredentials {
                        address: value.address,
                        nonce: value.nonce,
                        signature_expiration_ledger: value.signature_expiration_ledger,
                        signature: ScVal::Void,
                    }),
                )
            }
            _ => {
                return Err(
                    "detached token transfer requires a Soroban authorization preimage".to_owned(),
                )
            }
        };

    let entry = SorobanAuthorizationEntry {
        credentials,
        root_invocation: invocation,
    };
    if !entry.root_invocation.sub_invocations.is_empty() {
        return Err(
            "detached token transfer authorization must not contain sub-invocations".to_owned(),
        );
    }
    let SorobanAuthorizedFunction::ContractFn(call) = &entry.root_invocation.function else {
        return Err(
            "detached token transfer authorization must authorize a contract function".to_owned(),
        );
    };
    let contract_id = sc_address_string(&call.contract_address)?;
    if contract_id != request.token_contract_id {
        return Err(format!(
            "detached token transfer contract {contract_id} does not match expected {}",
            request.token_contract_id
        ));
    }
    if call.function_name.to_utf8_string_lossy() != "transfer" {
        return Err("detached token transfer authorization must call transfer".to_owned());
    }
    if call.args.len() != 3 {
        return Err(format!(
            "detached token transfer authorization has {} arguments; expected 3",
            call.args.len()
        ));
    }
    let from = scval_address_string(&call.args[0], "transfer from")?;
    if from != wallet.address {
        return Err(format!(
            "detached token transfer from {from} does not match wallet {}",
            wallet.address
        ));
    }
    let destination = scval_address_string(&call.args[1], "transfer destination")?;
    if destination != request.destination {
        return Err(format!(
            "detached token transfer destination {destination} does not match expected {}",
            request.destination
        ));
    }
    let amount = scval_i128(&call.args[2], "transfer amount")?;
    if amount != request.amount {
        return Err(format!(
            "detached token transfer amount {amount} does not match expected {}",
            request.amount
        ));
    }

    let unsigned_entry_xdr = authorization_entry_xdr(&entry)?;
    let prepared_signing = FresnicaSdk::new()
        .prepare_soroban_authorization_signing(
            unsigned_entry_xdr.clone(),
            network_passphrase(network)?.to_owned(),
        )
        .map_err(|error| format!("Unable to validate Soroban authorization: {error}"))?;
    if prepared_signing.authorization_preimage_xdr != request.authorization_preimage_xdr {
        return Err(
            "Soroban authorization preimage does not match the selected network and authorizer"
                .to_owned(),
        );
    }

    let review = DetachedTokenTransferAuthorizationReview {
        network: network.to_owned(),
        wallet_name: wallet.name,
        authorizer: wallet.address,
        credential_type: credential_type.to_owned(),
        token_contract_id: contract_id,
        destination,
        amount,
        nonce,
        signature_expiration_ledger,
    };
    Ok(PreparedDetachedTokenTransferAuthorization {
        review,
        entry,
        unsigned_entry_xdr,
        authorization_preimage_xdr: request.authorization_preimage_xdr,
    })
}

pub fn sign_detached_token_transfer_authorization(
    storage: &WalletStorage,
    prepared: &PreparedDetachedTokenTransferAuthorization,
    passcode: &str,
) -> Result<Vec<u8>, String> {
    sign_detached_token_transfer_authorization_with_system_auth(
        storage,
        prepared,
        Some(passcode),
        &[],
    )
}

pub fn sign_detached_token_transfer_authorization_with_system_auth(
    storage: &WalletStorage,
    prepared: &PreparedDetachedTokenTransferAuthorization,
    passcode: Option<&str>,
    system_auth_providers: &[SystemAuthUnlockProvider],
) -> Result<Vec<u8>, String> {
    prepared.assert_review_binding()?;
    let signers = local_signing_records(storage, &prepared.review.network)?;
    let system_auth = system_auth_provider_map(&signers, system_auth_providers)?;
    let signer = signers.get(&prepared.review.authorizer).ok_or_else(|| {
        format!(
            "No local signer capability for Soroban authorizer {}",
            prepared.review.authorizer
        )
    })?;
    let signed = if let Some(provider) = system_auth.get(&prepared.review.authorizer) {
        let slot = system_auth_slot(signer)?;
        match provider.release(&slot).map_err(|error| {
            format!(
                "System authentication for {} failed: {error}",
                prepared.review.authorizer
            )
        })? {
            SystemAuthRelease::UnlockKey(unlock_key) => sign_authorization_entry_with_unlock_key(
                signer,
                &prepared.review.network,
                &prepared.review.authorizer,
                prepared.unsigned_entry_xdr.clone(),
                unlock_key,
            )?,
            SystemAuthRelease::PassphraseRequired => {
                return Err(LOCAL_SOFTWARE_PASSPHRASE_REQUIRED.to_owned())
            }
            SystemAuthRelease::Cancelled => {
                return Err("System authentication cancelled".to_owned());
            }
            SystemAuthRelease::Failed(error) => {
                return Err(format!(
                    "System authentication for {} failed: {error}",
                    prepared.review.authorizer
                ))
            }
        }
    } else {
        let passcode = passcode.ok_or_else(|| LOCAL_SOFTWARE_PASSPHRASE_REQUIRED.to_owned())?;
        sign_authorization_entry(
            signer,
            &prepared.review.network,
            &prepared.review.authorizer,
            prepared.unsigned_entry_xdr.clone(),
            passcode,
        )?
    };
    let signed_entry = parse_authorization_entry_xdr(&signed)?;
    validate_signed_authorization(&prepared.entry, &signed_entry)?;
    extract_standard_ed25519_signature(&signed_entry, &prepared.review.authorizer)
}

fn classic_account_sc_address(public_key: &str) -> Result<ScAddress, String> {
    let public = StrkeyPublicKey::from_string(public_key)
        .map_err(|_| "invalid detached token transfer authorizer".to_owned())?;
    Ok(ScAddress::Account(stellar_xdr::AccountId(
        PublicKey::PublicKeyTypeEd25519(Uint256(public.0)),
    )))
}

fn extract_standard_ed25519_signature(
    entry: &SorobanAuthorizationEntry,
    expected_public_key: &str,
) -> Result<Vec<u8>, String> {
    let signature = match &entry.credentials {
        SorobanCredentials::Address(credentials) | SorobanCredentials::AddressV2(credentials) => {
            &credentials.signature
        }
        _ => return Err("signed Soroban authorization has unsupported credentials".to_owned()),
    };
    let ScVal::Vec(Some(values)) = signature else {
        return Err("signed Soroban authorization has no standard signature vector".to_owned());
    };
    if values.len() != 1 {
        return Err("signed Soroban authorization must contain exactly one signature".to_owned());
    }
    let ScVal::Map(Some(fields)) = &values[0] else {
        return Err("signed Soroban authorization signature is malformed".to_owned());
    };
    let mut public_key = None;
    let mut signature = None;
    for field in fields.iter() {
        let ScVal::Symbol(key) = &field.key else {
            return Err("signed Soroban authorization signature key is malformed".to_owned());
        };
        let ScVal::Bytes(value) = &field.val else {
            return Err("signed Soroban authorization signature value is malformed".to_owned());
        };
        match key.to_utf8_string_lossy().as_str() {
            "public_key" => public_key = Some(value.0.iter().copied().collect::<Vec<_>>()),
            "signature" => signature = Some(value.0.iter().copied().collect::<Vec<_>>()),
            _ => {
                return Err(
                    "signed Soroban authorization signature contains unknown fields".to_owned(),
                )
            }
        }
    }
    let expected = StrkeyPublicKey::from_string(expected_public_key)
        .map_err(|_| "invalid expected Soroban authorization signer".to_owned())?;
    if public_key.as_deref() != Some(expected.0.as_slice()) {
        return Err("signed Soroban authorization was produced by the wrong public key".to_owned());
    }
    let signature = signature.ok_or_else(|| {
        "signed Soroban authorization signature is missing signature bytes".to_owned()
    })?;
    if signature.len() != 64 {
        return Err("signed Soroban authorization signature must contain 64 bytes".to_owned());
    }
    Ok(signature)
}

pub fn authorize_prepared_soroban(
    storage: &WalletStorage,
    prepared: &mut PreparedSorobanTransaction,
    passcode: &str,
) -> Result<(), String> {
    authorize_prepared_soroban_with_system_auth(storage, prepared, Some(passcode), &[])
}

pub fn authorize_prepared_soroban_with_system_auth(
    storage: &WalletStorage,
    prepared: &mut PreparedSorobanTransaction,
    passcode: Option<&str>,
    system_auth_providers: &[SystemAuthUnlockProvider],
) -> Result<(), String> {
    prepared.assert_review_binding()?;
    if prepared.requires_authorization_approval && !prepared.authorization_approved {
        return Err(
            "Review and approve the complete Soroban authorization trees before signing".to_owned(),
        );
    }
    if prepared.authorized_envelope_xdr.is_some() {
        return Err("Soroban authorization has already been applied".to_owned());
    }
    let network = prepared.review.network.clone();
    let signers = local_signing_records(storage, &network)?;
    let system_auth = system_auth_provider_map(&signers, system_auth_providers)?;
    let mut entries = invoke_auth_entries(&prepared.envelope)?.to_vec();
    if entries.len() != prepared.review.auth_entry_count {
        return Err("Soroban authorization entry count changed after review".to_owned());
    }

    for entry in entries.iter_mut() {
        match &entry.credentials {
            SorobanCredentials::SourceAccount => continue,
            SorobanCredentials::Address(credentials)
            | SorobanCredentials::AddressV2(credentials) => {
                let authorizer = direct_classic_authorizer(credentials)?;
                let signer = signers.get(&authorizer).ok_or_else(|| {
                    format!("No local signer capability for Soroban authorizer {authorizer}")
                })?;
                let unsigned = authorization_entry_xdr(entry)?;
                let signed = if let Some(provider) = system_auth.get(&authorizer) {
                    let slot = system_auth_slot(signer)?;
                    match provider.release(&slot).map_err(|error| {
                        format!("System authentication for {authorizer} failed: {error}")
                    })? {
                        SystemAuthRelease::UnlockKey(unlock_key) => {
                            sign_authorization_entry_with_unlock_key(
                                signer,
                                &network,
                                &authorizer,
                                unsigned.clone(),
                                unlock_key,
                            )?
                        }
                        SystemAuthRelease::PassphraseRequired => {
                            return Err(LOCAL_SOFTWARE_PASSPHRASE_REQUIRED.to_owned());
                        }
                        SystemAuthRelease::Cancelled => {
                            return Err("System authentication cancelled".to_owned());
                        }
                        SystemAuthRelease::Failed(error) => {
                            return Err(format!(
                                "System authentication for {authorizer} failed: {error}"
                            ));
                        }
                    }
                } else {
                    let passcode =
                        passcode.ok_or_else(|| LOCAL_SOFTWARE_PASSPHRASE_REQUIRED.to_owned())?;
                    sign_authorization_entry(
                        signer,
                        &network,
                        &authorizer,
                        unsigned.clone(),
                        passcode,
                    )?
                };
                if signed == unsigned {
                    return Err("Soroban authorization signer returned no signature".to_owned());
                }
                let signed_entry = parse_authorization_entry_xdr(&signed)?;
                validate_signed_authorization(entry, &signed_entry)?;
                *entry = signed_entry;
            }
            SorobanCredentials::AddressWithDelegates(_) => {
                return Err(
                    "Delegated Soroban authorization requires a concrete provider".to_owned(),
                )
            }
        }
    }

    replace_invoke_auth_entries(&mut prepared.envelope, entries)?;
    prepared.bind_authorized_envelope()?;
    prepared.assert_review_binding()
}

pub fn sign_prepared_soroban(
    storage: &WalletStorage,
    prepared: &mut PreparedSorobanTransaction,
    horizon: &HorizonGateway,
    passcode: &str,
) -> Result<(), String> {
    sign_prepared_soroban_with_providers(storage, prepared, horizon, Some(passcode), &[], &[])
}

pub fn sign_prepared_soroban_with_providers(
    storage: &WalletStorage,
    prepared: &mut PreparedSorobanTransaction,
    horizon: &HorizonGateway,
    passcode: Option<&str>,
    system_auth_providers: &[SystemAuthUnlockProvider],
    external_providers: &[ExternalEd25519SigningProvider],
) -> Result<(), String> {
    if prepared.authorized_envelope_xdr.is_none() {
        return Err(
            "Authorize the reviewed Soroban transaction before envelope signing".to_owned(),
        );
    }
    if prepared.envelope_signing_complete {
        return Err("Soroban transaction envelope signing has already completed".to_owned());
    }
    prepared.assert_review_binding()?;
    ensure_transaction_not_expired(&prepared.envelope)?;
    let authorization = load_classic_ledger_authorization_plan(horizon, &prepared.envelope)?;
    sign_with_ed25519_providers(
        storage,
        &authorization,
        &prepared.review.network,
        &mut prepared.envelope,
        passcode,
        system_auth_providers,
        external_providers,
    )?;
    prepared.assert_submit_binding()?;
    prepared.envelope_signing_complete = true;
    Ok(())
}

pub async fn submit_prepared_soroban(
    storage: &WalletStorage,
    rpc: &RpcGateway,
    prepared: &PreparedSorobanTransaction,
) -> Result<TransactionSubmission, String> {
    if !prepared.envelope_signing_complete {
        return Err("Sign the authorized Soroban transaction before submission".to_owned());
    }
    if rpc.network() != prepared.review.network {
        return Err("Soroban transaction network does not match RPC gateway".to_owned());
    }
    prepared.assert_submit_binding()?;

    let expected_hash = prepared.signing_transaction_hash_hex();
    match rpc.submit_transaction(&prepared.envelope).await {
        Ok(returned_hash) if returned_hash != expected_hash => remember_uncertain(
            storage,
            prepared,
            &expected_hash,
            "Stellar RPC returned a different transaction hash",
        ),
        Ok(_) => poll_submission(storage, rpc, prepared, &expected_hash).await,
        Err(RpcSubmissionError::Rejected(message)) => Err(format!(
            "Soroban transaction rejected ({expected_hash}): {message}"
        )),
        Err(RpcSubmissionError::Uncertain(message)) => {
            remember_uncertain(storage, prepared, &expected_hash, &message)
        }
    }
}

async fn poll_submission(
    storage: &WalletStorage,
    rpc: &RpcGateway,
    prepared: &PreparedSorobanTransaction,
    tx_hash: &str,
) -> Result<TransactionSubmission, String> {
    for attempt in 0..SUBMISSION_POLL_ATTEMPTS {
        match rpc.transaction_status(tx_hash).await {
            Ok(RpcTransactionStatus::Success { ledger }) => {
                return Ok(TransactionSubmission {
                    hash: tx_hash.to_owned(),
                    ledger,
                })
            }
            Ok(RpcTransactionStatus::Failed { details, .. }) => {
                return Err(format!("Soroban transaction failed ({tx_hash}): {details}"))
            }
            Ok(RpcTransactionStatus::NotFound) if attempt + 1 < SUBMISSION_POLL_ATTEMPTS => {
                tokio::time::sleep(SUBMISSION_POLL_DELAY).await;
            }
            Ok(RpcTransactionStatus::NotFound) => {
                return remember_uncertain(
                    storage,
                    prepared,
                    tx_hash,
                    "Stellar RPC did not report a terminal transaction status in time",
                )
            }
            Err(message) => return remember_uncertain(storage, prepared, tx_hash, &message),
        }
    }
    unreachable!("submission polling loop always returns")
}

async fn reconcile_pending_soroban(
    storage: &WalletStorage,
    rpc: &RpcGateway,
    wallet: &WalletRecord,
) -> Result<(), String> {
    PendingTransactionStore::for_home(storage.home())
        .reconcile_with_async(rpc.network(), &wallet.address, |tx_hash| async move {
            Ok(rpc.transaction_status(&tx_hash).await?.is_terminal())
        })
        .await
}

fn remember_uncertain(
    storage: &WalletStorage,
    prepared: &PreparedSorobanTransaction,
    tx_hash: &str,
    message: &str,
) -> Result<TransactionSubmission, String> {
    let persist_result = PendingTransactionStore::for_home(storage.home()).remember(
        &prepared.review.network,
        &prepared.review.fee_payer,
        tx_hash,
        "soroban",
    );
    match persist_result {
        Ok(()) => Err(format!(
            "Soroban transaction submission status is uncertain for {tx_hash}: {message}. A pending record was saved; Fresnica will reconcile this hash before allowing another write from the account."
        )),
        Err(persist_error) => Err(format!(
            "Soroban transaction submission status is uncertain for {tx_hash}: {message}. Fresnica could not persist pending-transaction protection: {persist_error}. Do not retry until you verify the transaction hash manually."
        )),
    }
}

fn build_candidate_for_source(
    source_account: &str,
    request: &SorobanInvokeRequest,
    current_sequence: i64,
    inclusion_fee_stroops: u32,
) -> Result<TransactionEnvelope, String> {
    let contract = StrkeyContract::from_str(&request.contract_id)
        .map_err(|_| "Soroban contract_id must be a valid C address".to_owned())?;
    let function_name = ScSymbol::try_from(request.function_name.as_bytes().to_vec())
        .map_err(|_| "Soroban function name must fit an ScSymbol".to_owned())?;
    let args: VecM<ScVal> = request
        .args
        .clone()
        .try_into()
        .map_err(|_| "Too many Soroban invocation arguments".to_owned())?;
    let host_function = HostFunction::InvokeContract(InvokeContractArgs {
        contract_address: ScAddress::Contract(ContractId(Hash(contract.0))),
        function_name,
        args,
    });
    build_single_operation_envelope(
        source_account,
        OperationBody::InvokeHostFunction(InvokeHostFunctionOp {
            host_function,
            auth: VecM::default(),
        }),
        current_sequence,
        inclusion_fee_stroops,
        None,
    )
}

fn assemble_reviewed_transaction(
    wallet_name: String,
    network: &str,
    request: &SorobanInvokeRequest,
    candidate: TransactionEnvelope,
    simulation: SimulateTransactionResponse,
) -> Result<PreparedSorobanTransaction, String> {
    validate_soroban_simulation(&simulation)?;

    let TransactionEnvelope::Tx(mut envelope) = candidate else {
        return Err("Soroban v1 requires a TransactionEnvelope v1".to_owned());
    };
    if !envelope.signatures.is_empty() {
        return Err("Soroban candidate must be unsigned before simulation".to_owned());
    }
    if envelope.tx.operations.len() != 1 {
        return Err("Soroban v1 requires exactly one InvokeHostFunction operation".to_owned());
    }
    if !matches!(envelope.tx.ext, TransactionExt::V0) {
        return Err("Soroban candidate must not contain preassembled transaction data".to_owned());
    }

    let operation_source = operation_source_string(&envelope)?;
    let mut operations: Vec<_> = envelope.tx.operations.clone().into();
    let operation = operations
        .get_mut(0)
        .ok_or_else(|| "Soroban transaction is missing its operation".to_owned())?;
    let OperationBody::InvokeHostFunction(invoke) = &mut operation.body else {
        return Err("Soroban v1 supports only InvokeHostFunction".to_owned());
    };
    if !invoke.auth.is_empty() {
        return Err(
            "Soroban candidate must not contain preexisting authorization entries".to_owned(),
        );
    }
    let HostFunction::InvokeContract(call) = &invoke.host_function else {
        return Err("Soroban v1 supports only invoke-contract host functions".to_owned());
    };

    let mut auth = Vec::new();
    for encoded in &simulation.results[0].auth {
        let bytes = STANDARD
            .decode(encoded)
            .map_err(|_| "Stellar RPC returned invalid authorization base64".to_owned())?;
        auth.push(
            SorobanAuthorizationEntry::from_xdr(&bytes, Limits::depth(XDR_DEPTH_LIMIT))
                .map_err(|_| "Stellar RPC returned invalid authorization XDR".to_owned())?,
        );
    }
    let authorization_expiration_ledger = simulation
        .latest_ledger
        .checked_add(request.authorization_lifetime_ledgers)
        .ok_or_else(|| {
            "Soroban authorization expiration exceeds ledger sequence range".to_owned()
        })?;
    let mut detached_auth_count = 0usize;
    for entry in &mut auth {
        if let Some(credentials) = address_credentials_mut(entry) {
            if !matches!(credentials.signature, ScVal::Void) {
                return Err("Soroban simulation produced pre-signed authorization".to_owned());
            }
            credentials.signature_expiration_ledger = authorization_expiration_ledger;
            detached_auth_count += 1;
        }
    }
    let requires_authorization_approval = auth.iter().any(|entry| {
        let root = &entry.root_invocation;
        !root.sub_invocations.is_empty()
            || !matches!(&root.function, SorobanAuthorizedFunction::ContractFn(authorized) if authorized == call)
    });
    let authorizations = review_authorizations(&auth, &operation_source)?;
    invoke.auth = auth
        .try_into()
        .map_err(|_| "Stellar RPC returned too many authorization entries".to_owned())?;
    envelope.tx.operations = operations
        .try_into()
        .map_err(|_| "Soroban transaction contains too many operations".to_owned())?;

    let transaction_data = simulation
        .transaction_data()
        .map_err(|error| format!("Stellar RPC returned invalid transaction data: {error}"))?;
    if transaction_data.resource_fee < 0 {
        return Err("Soroban simulation produced a negative resource fee".to_owned());
    }
    let inclusion_fee_stroops = envelope.tx.fee;
    let total_fee = u64::from(inclusion_fee_stroops)
        .checked_add(simulation.min_resource_fee)
        .ok_or_else(|| "Soroban total fee overflow".to_owned())?;
    if transaction_data.resource_fee as u64 > total_fee {
        return Err("Soroban simulation resource fee exceeds the total transaction fee".to_owned());
    }
    envelope.tx.fee = u32::try_from(total_fee).map_err(|_| {
        "Soroban total fee exceeds a v1 transaction fee; fee-bump support is not implemented"
            .to_owned()
    })?;
    envelope.tx.ext = TransactionExt::V1(transaction_data.clone());

    let envelope = TransactionEnvelope::Tx(envelope);
    let reviewed_envelope_xdr = transaction_xdr_bytes(&envelope)?;
    let reviewed_transaction_hash = transaction_hash_bytes(&envelope, network)?;
    let review = SorobanReview {
        wallet_name,
        fee_payer: transaction_source_string(&envelope)?,
        operation_source,
        contract_id: request.contract_id.clone(),
        function_name: request.function_name.clone(),
        argument_count: request.args.len(),
        authorizers: authorizations
            .iter()
            .map(|entry| entry.authorizer.clone())
            .collect(),
        credential_types: authorizations
            .iter()
            .map(|entry| entry.credential_type.clone())
            .collect(),
        auth_entry_count: authorizations.len(),
        authorizations,
        total_fee_stroops: u32::try_from(total_fee).expect("total fee was range checked"),
        resource_fee_stroops: transaction_data.resource_fee,
        inclusion_fee_stroops,
        min_resource_fee_stroops: simulation.min_resource_fee,
        simulation_ledger: simulation.latest_ledger,
        authorization_expiration_ledger: (detached_auth_count > 0)
            .then_some(authorization_expiration_ledger),
        network: network.to_owned(),
        transaction_hash: hex(&reviewed_transaction_hash),
    };

    Ok(PreparedSorobanTransaction {
        envelope,
        review,
        reviewed_envelope_xdr,
        reviewed_transaction_hash,
        requires_authorization_approval,
        authorization_approved: false,
        authorized_envelope_xdr: None,
        authorized_transaction_hash: None,
        envelope_signing_complete: false,
    })
}

fn authorization_entry_xdr(entry: &SorobanAuthorizationEntry) -> Result<Vec<u8>, String> {
    entry
        .to_xdr(Limits::depth(XDR_DEPTH_LIMIT))
        .map_err(|error| format!("Unable to encode Soroban authorization: {error}"))
}

fn parse_authorization_entry_xdr(encoded: &[u8]) -> Result<SorobanAuthorizationEntry, String> {
    SorobanAuthorizationEntry::from_xdr(encoded, Limits::depth(XDR_DEPTH_LIMIT))
        .map_err(|error| format!("Signed Soroban authorization is invalid: {error}"))
}

fn review_authorizations(
    entries: &[SorobanAuthorizationEntry],
    operation_source: &str,
) -> Result<Vec<SorobanAuthorizationReview>, String> {
    entries
        .iter()
        .map(|entry| {
            let (credential_type, credentials) = match &entry.credentials {
                SorobanCredentials::SourceAccount => ("source-account", None),
                SorobanCredentials::Address(credentials) => ("address", Some(credentials)),
                SorobanCredentials::AddressV2(credentials) => ("address-v2", Some(credentials)),
                SorobanCredentials::AddressWithDelegates(_) => {
                    return Err(
                        "Delegated Soroban authorization requires a concrete provider".to_owned(),
                    );
                }
            };
            let authorizer = match credentials {
                Some(credentials) => sc_address_string(&credentials.address)?,
                None => operation_source.to_owned(),
            };
            Ok(SorobanAuthorizationReview {
                authorizer,
                credential_type: credential_type.to_owned(),
                nonce: credentials.map(|credentials| credentials.nonce),
                signature_expiration_ledger: credentials
                    .map(|credentials| credentials.signature_expiration_ledger),
                invocation: review_invocation(&entry.root_invocation)?,
            })
        })
        .collect()
}

fn review_invocation(
    invocation: &SorobanAuthorizedInvocation,
) -> Result<SorobanInvocationReview, String> {
    let SorobanAuthorizedFunction::ContractFn(call) = &invocation.function else {
        return Err("Unsupported Soroban authorization invocation for review".to_owned());
    };
    Ok(SorobanInvocationReview {
        contract_id: sc_address_string(&call.contract_address)?,
        function_name: call
            .function_name
            .to_utf8_string()
            .map_err(|_| "Soroban authorization has an invalid function name".to_owned())?,
        arguments: call.args.to_vec(),
        sub_invocations: invocation
            .sub_invocations
            .iter()
            .map(review_invocation)
            .collect::<Result<_, _>>()?,
    })
}

fn direct_classic_authorizer(credentials: &SorobanAddressCredentials) -> Result<String, String> {
    match &credentials.address {
        ScAddress::Account(_) => sc_address_string(&credentials.address),
        _ => Err(
            "Unsupported detached Soroban authorizer; only Classic G accounts are supported"
                .to_owned(),
        ),
    }
}

fn scval_address_string(value: &ScVal, label: &str) -> Result<String, String> {
    match value {
        ScVal::Address(address) => sc_address_string(address),
        _ => Err(format!("detached token {label} must be an address")),
    }
}

fn scval_i128(value: &ScVal, label: &str) -> Result<i128, String> {
    match value {
        ScVal::I128(parts) => Ok(((parts.hi as i128) << 64) | parts.lo as i128),
        _ => Err(format!("detached token {label} must be an i128")),
    }
}

fn validate_signed_authorization(
    reviewed: &SorobanAuthorizationEntry,
    signed: &SorobanAuthorizationEntry,
) -> Result<(), String> {
    let mut reviewed_semantics = reviewed.clone();
    let mut signed_semantics = signed.clone();
    set_signature_void(&mut reviewed_semantics)?;
    set_signature_void(&mut signed_semantics)?;
    if reviewed_semantics != signed_semantics {
        return Err("Soroban signer changed reviewed authorization meaning".to_owned());
    }
    if reviewed == signed {
        return Err("Soroban authorization signer returned no signature".to_owned());
    }
    Ok(())
}

fn set_signature_void(entry: &mut SorobanAuthorizationEntry) -> Result<(), String> {
    match &mut entry.credentials {
        SorobanCredentials::Address(credentials) | SorobanCredentials::AddressV2(credentials) => {
            credentials.signature = ScVal::Void;
            Ok(())
        }
        SorobanCredentials::AddressWithDelegates(_) => {
            Err("Delegated Soroban authorization requires a concrete provider".to_owned())
        }
        SorobanCredentials::SourceAccount => {
            Err("Source-account authorization does not carry a detached signature".to_owned())
        }
    }
}

fn system_auth_provider_map<'a>(
    signers: &BTreeMap<String, WalletRecord>,
    providers: &'a [SystemAuthUnlockProvider],
) -> Result<BTreeMap<String, &'a SystemAuthUnlockProvider>, String> {
    let mut mapped = BTreeMap::new();
    for provider in providers {
        if !signers.contains_key(provider.public_key()) {
            return Err(format!(
                "system-auth provider {} has no matching local protected software signer",
                provider.public_key()
            ));
        }
        if mapped
            .insert(provider.public_key().to_owned(), provider)
            .is_some()
        {
            return Err(format!(
                "duplicate system-auth provider: {}",
                provider.public_key()
            ));
        }
    }
    Ok(mapped)
}

fn sign_authorization_entry_with_unlock_key(
    record: &WalletRecord,
    network: &str,
    expected_authorizer: &str,
    authorization_entry_xdr: Vec<u8>,
    unlock_key: Vec<u8>,
) -> Result<Vec<u8>, String> {
    if record.watch_only() || record.secret.is_none() {
        return Err(format!("wallet \"{}\" is watch-only", record.name));
    }
    let protected_json = serde_json::to_string(
        record
            .secret
            .as_ref()
            .ok_or_else(|| "wallet has no protected signing material".to_owned())?,
    )
    .map_err(|error| format!("Unable to encode protected signing material: {error}"))?;
    FresnicaSdk::new()
        .sign_soroban_authorization_xdr(
            protected_json,
            unlock_key,
            expected_authorizer.to_owned(),
            authorization_entry_xdr,
            network_passphrase(network)?.to_owned(),
        )
        .map_err(|error| match error.code {
            SdkErrorCode::InvalidUnlockKey => {
                "Unable to unlock Soroban authorizer: invalid system-auth unlock key".to_owned()
            }
            _ => format!("Unable to sign Soroban authorization: {error}"),
        })
}

fn sign_authorization_entry(
    record: &WalletRecord,
    network: &str,
    expected_authorizer: &str,
    authorization_entry_xdr: Vec<u8>,
    passcode: &str,
) -> Result<Vec<u8>, String> {
    if record.watch_only() || record.secret.is_none() {
        return Err(format!("wallet \"{}\" is watch-only", record.name));
    }
    let protected_json = serde_json::to_string(
        record
            .secret
            .as_ref()
            .ok_or_else(|| "wallet has no protected signing material".to_owned())?,
    )
    .map_err(|error| format!("Unable to encode protected signing material: {error}"))?;
    FresnicaSdk::new()
        .sign_soroban_authorization_xdr_with_passcode(
            protected_json,
            passcode.to_owned(),
            expected_authorizer.to_owned(),
            authorization_entry_xdr,
            network_passphrase(network)?.to_owned(),
        )
        .map_err(|error| match error.code {
            SdkErrorCode::InvalidPasscode => {
                "Unable to unlock Soroban authorizer: invalid Fresnica passcode".to_owned()
            }
            _ => format!("Unable to sign Soroban authorization: {error}"),
        })
}

fn local_signing_records(
    storage: &WalletStorage,
    network: &str,
) -> Result<BTreeMap<String, WalletRecord>, String> {
    Ok(storage
        .list()?
        .into_iter()
        .filter(|record| {
            record.network == network && !record.watch_only() && record.secret.is_some()
        })
        .map(|record| (record.address.clone(), record))
        .collect())
}

fn address_credentials_mut(
    entry: &mut SorobanAuthorizationEntry,
) -> Option<&mut SorobanAddressCredentials> {
    match &mut entry.credentials {
        SorobanCredentials::Address(credentials) | SorobanCredentials::AddressV2(credentials) => {
            Some(credentials)
        }
        SorobanCredentials::AddressWithDelegates(credentials) => {
            Some(&mut credentials.address_credentials)
        }
        SorobanCredentials::SourceAccount => None,
    }
}

fn invoke_auth_entries(
    envelope: &TransactionEnvelope,
) -> Result<&[SorobanAuthorizationEntry], String> {
    let TransactionEnvelope::Tx(envelope) = envelope else {
        return Err("Soroban v1 requires a TransactionEnvelope v1".to_owned());
    };
    if envelope.tx.operations.len() != 1 {
        return Err("Soroban v1 requires exactly one InvokeHostFunction operation".to_owned());
    }
    let OperationBody::InvokeHostFunction(invoke) = &envelope.tx.operations[0].body else {
        return Err("Soroban v1 supports only InvokeHostFunction".to_owned());
    };
    Ok(invoke.auth.as_ref())
}

fn replace_invoke_auth_entries(
    envelope: &mut TransactionEnvelope,
    entries: Vec<SorobanAuthorizationEntry>,
) -> Result<(), String> {
    let TransactionEnvelope::Tx(envelope) = envelope else {
        return Err("Soroban v1 requires a TransactionEnvelope v1".to_owned());
    };
    if envelope.tx.operations.len() != 1 {
        return Err("Soroban v1 requires exactly one InvokeHostFunction operation".to_owned());
    }
    let mut operations: Vec<_> = envelope.tx.operations.clone().into();
    let OperationBody::InvokeHostFunction(invoke) = &mut operations[0].body else {
        return Err("Soroban v1 supports only InvokeHostFunction".to_owned());
    };
    invoke.auth = entries
        .try_into()
        .map_err(|_| "Too many Soroban authorization entries".to_owned())?;
    envelope.tx.operations = operations
        .try_into()
        .map_err(|_| "Soroban transaction contains too many operations".to_owned())?;
    Ok(())
}

fn transaction_source_string(envelope: &TransactionEnvelope) -> Result<String, String> {
    let TransactionEnvelope::Tx(envelope) = envelope else {
        return Err("Soroban v1 requires a TransactionEnvelope v1".to_owned());
    };
    Ok(muxed_account_string(&envelope.tx.source_account))
}

fn operation_source_string(
    envelope: &stellar_xdr::TransactionV1Envelope,
) -> Result<String, String> {
    let operation = envelope
        .tx
        .operations
        .first()
        .ok_or_else(|| "Soroban transaction is missing its operation".to_owned())?;
    Ok(operation
        .source_account
        .as_ref()
        .map(muxed_account_string)
        .unwrap_or_else(|| muxed_account_string(&envelope.tx.source_account)))
}

fn muxed_account_string(account: &stellar_xdr::MuxedAccount) -> String {
    match account {
        stellar_xdr::MuxedAccount::Ed25519(Uint256(bytes)) => {
            format!("{}", StrkeyPublicKey(*bytes))
        }
        stellar_xdr::MuxedAccount::MuxedEd25519(muxed) => {
            format!("{}", StrkeyPublicKey(muxed.ed25519.0))
        }
    }
}

fn sc_address_string(address: &ScAddress) -> Result<String, String> {
    match address {
        ScAddress::Account(stellar_xdr::AccountId(PublicKey::PublicKeyTypeEd25519(Uint256(
            bytes,
        )))) => Ok(format!("{}", StrkeyPublicKey(*bytes))),
        ScAddress::Contract(ContractId(Hash(bytes))) => Ok(format!("{}", StrkeyContract(*bytes))),
        _ => Err("Unsupported Soroban authorization address type".to_owned()),
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        write!(&mut output, "{byte:02x}").expect("writing to String cannot fail");
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        import_secret_record, import_watch_record, plan_classic_ledger_authorization,
        AuthorizationThreshold,
    };
    use stellar_rpc_client::SimulateHostFunctionResultRaw;
    use stellar_xdr::{
        Int128Parts, LedgerFootprint, PublicKey, SequenceNumber, SorobanResources,
        SorobanTransactionData, SorobanTransactionDataExt, WriteXdr,
    };

    const ACCOUNT: &str = "GDLVVGABQKYQVN6VJP7NHSLEA45A5YLS6PNKMIZFV4BBU2HXA5IRVHUR";
    const OTHER_ACCOUNT: &str = "GAXUGZINCMWFE5WPBMF4H75RYIH522TEGLZHGI7QXRDNGLEUFZJ4RWNY";
    const SECRET: &str = "SCOWDMM5576VUYF2QRFPJEXMFTCEISOFNF5TE2IZOA52YAY4VZ7WBQNO";
    const PASSCODE: &str = "correct horse battery staple";
    const TESTNET: &str = "testnet";

    fn transaction_data(resource_fee: i64) -> SorobanTransactionData {
        SorobanTransactionData {
            resources: SorobanResources {
                footprint: LedgerFootprint {
                    read_only: VecM::default(),
                    read_write: VecM::default(),
                },
                instructions: 100,
                disk_read_bytes: 5,
                write_bytes: 6,
            },
            resource_fee,
            ext: SorobanTransactionDataExt::V0,
        }
    }

    fn simulation(auth: SorobanAuthorizationEntry) -> SimulateTransactionResponse {
        let transaction_data = transaction_data(4_900);
        SimulateTransactionResponse {
            min_resource_fee: 4_900,
            results: vec![SimulateHostFunctionResultRaw {
                auth: vec![STANDARD.encode(authorization_entry_xdr(&auth).unwrap())],
                xdr: STANDARD.encode(ScVal::Void.to_xdr(Limits::none()).unwrap()),
            }],
            transaction_data: STANDARD.encode(transaction_data.to_xdr(Limits::none()).unwrap()),
            latest_ledger: 123_456,
            ..Default::default()
        }
    }

    fn source_auth() -> SorobanAuthorizationEntry {
        SorobanAuthorizationEntry {
            credentials: SorobanCredentials::SourceAccount,
            root_invocation: SorobanAuthorizedInvocation {
                function: SorobanAuthorizedFunction::ContractFn(InvokeContractArgs {
                    contract_address: ScAddress::Contract(ContractId(Hash([0; 32]))),
                    function_name: ScSymbol::try_from(b"transfer".to_vec()).unwrap(),
                    args: VecM::default(),
                }),
                sub_invocations: VecM::default(),
            },
        }
    }

    fn address_auth(address: ScAddress) -> SorobanAuthorizationEntry {
        SorobanAuthorizationEntry {
            credentials: SorobanCredentials::AddressV2(SorobanAddressCredentials {
                address,
                nonce: 42,
                signature_expiration_ledger: 0,
                signature: ScVal::Void,
            }),
            root_invocation: source_auth().root_invocation,
        }
    }

    fn account_address(value: &str) -> ScAddress {
        let public = StrkeyPublicKey::from_string(value).unwrap();
        ScAddress::Account(stellar_xdr::AccountId(PublicKey::PublicKeyTypeEd25519(
            Uint256(public.0),
        )))
    }

    fn i128_value(value: i128) -> ScVal {
        ScVal::I128(Int128Parts {
            hi: (value >> 64) as i64,
            lo: value as u64,
        })
    }

    fn detached_token_transfer_auth(
        token: StrkeyContract,
        destination: &str,
        amount: i128,
    ) -> SorobanAuthorizationEntry {
        SorobanAuthorizationEntry {
            credentials: SorobanCredentials::AddressV2(SorobanAddressCredentials {
                address: account_address(ACCOUNT),
                nonce: 42,
                signature_expiration_ledger: 123_999,
                signature: ScVal::Void,
            }),
            root_invocation: SorobanAuthorizedInvocation {
                function: SorobanAuthorizedFunction::ContractFn(InvokeContractArgs {
                    contract_address: ScAddress::Contract(ContractId(Hash(token.0))),
                    function_name: ScSymbol::try_from(b"transfer".to_vec()).unwrap(),
                    args: VecM::try_from(vec![
                        ScVal::Address(account_address(ACCOUNT)),
                        ScVal::Address(account_address(destination)),
                        i128_value(amount),
                    ])
                    .unwrap(),
                }),
                sub_invocations: VecM::default(),
            },
        }
    }

    fn detached_token_transfer_preimage(
        auth: &SorobanAuthorizationEntry,
        network: &str,
    ) -> Vec<u8> {
        FresnicaSdk::new()
            .prepare_soroban_authorization_signing(
                authorization_entry_xdr(auth).unwrap(),
                network_passphrase(network).unwrap().to_owned(),
            )
            .unwrap()
            .authorization_preimage_xdr
    }

    fn legacy_detached_token_transfer_auth(
        token: StrkeyContract,
        destination: &str,
        amount: i128,
    ) -> SorobanAuthorizationEntry {
        let mut auth = detached_token_transfer_auth(token, destination, amount);
        let SorobanCredentials::AddressV2(credentials) = auth.credentials else {
            unreachable!();
        };
        auth.credentials = SorobanCredentials::Address(credentials);
        auth
    }

    fn candidate(request: &SorobanInvokeRequest) -> TransactionEnvelope {
        let record = WalletRecord {
            name: "main".to_owned(),
            address: ACCOUNT.to_owned(),
            wallet_type: "watch-only".to_owned(),
            network: TESTNET.to_owned(),
            secret: None,
            metadata: Default::default(),
        };
        build_candidate_for_source(&record.address, request, 7, 100).unwrap()
    }

    #[test]
    fn simulation_assembly_is_reviewed_after_auth_expiry_and_resource_fee() {
        let request =
            SorobanInvokeRequest::new(format!("{}", StrkeyContract([0; 32])), "transfer", vec![]);
        let prepared = assemble_reviewed_transaction(
            "main".to_owned(),
            TESTNET,
            &request,
            candidate(&request),
            simulation(source_auth()),
        )
        .unwrap();

        assert_eq!(prepared.review.total_fee_stroops, 5_000);
        assert_eq!(prepared.review.resource_fee_stroops, 4_900);
        assert_eq!(prepared.review.inclusion_fee_stroops, 100);
        assert_eq!(prepared.review.authorizers, vec![ACCOUNT]);
        assert_eq!(prepared.review.credential_types, vec!["source-account"]);
        assert!(!prepared.requires_authorization_approval());
        assert_eq!(prepared.review.authorization_expiration_ledger, None);
        assert_eq!(prepared.review.simulation_ledger, 123_456);
        prepared.assert_review_binding().unwrap();
    }

    #[test]
    fn additional_authorization_calls_require_approval_of_the_exact_tree_and_transaction() {
        let contract = format!("{}", StrkeyContract([0; 32]));
        let request = SorobanInvokeRequest::new(&contract, "transfer", vec![]);
        let mut auth = source_auth();
        let child = SorobanAuthorizedInvocation {
            function: SorobanAuthorizedFunction::ContractFn(InvokeContractArgs {
                contract_address: ScAddress::Contract(ContractId(Hash([1; 32]))),
                function_name: ScSymbol::try_from(b"record_status".to_vec()).unwrap(),
                args: VecM::try_from(vec![ScVal::U32(7)]).unwrap(),
            }),
            sub_invocations: VecM::default(),
        };
        auth.root_invocation.sub_invocations = VecM::try_from(vec![child]).unwrap();
        let mut prepared = assemble_reviewed_transaction(
            "main".to_owned(),
            TESTNET,
            &request,
            candidate(&request),
            simulation(auth),
        )
        .unwrap();

        let review = prepared.review.clone();
        let invocation = &review.authorizations[0].invocation;
        assert_eq!(invocation.contract_id, contract);
        assert_eq!(invocation.function_name, "transfer");
        assert_eq!(
            invocation.sub_invocations[0].contract_id,
            format!("{}", StrkeyContract([1; 32]))
        );
        assert_eq!(invocation.sub_invocations[0].function_name, "record_status");
        assert_eq!(invocation.sub_invocations[0].arguments, vec![ScVal::U32(7)]);
        assert!(prepared.requires_authorization_approval());

        let root = std::env::temp_dir().join(format!(
            "fresnica-soroban-additional-authorization-{}",
            std::process::id()
        ));
        let storage = WalletStorage::new(&root).unwrap();
        let error = authorize_prepared_soroban(&storage, &mut prepared, PASSCODE).unwrap_err();
        assert!(error.contains("approve the complete Soroban authorization trees"));

        let mut incomplete = review.authorizations.clone();
        incomplete[0].invocation.sub_invocations.clear();
        assert!(prepared
            .approve_authorizations(&review.transaction_hash, &incomplete)
            .is_err());
        assert!(prepared
            .approve_authorizations("wrong hash", &review.authorizations)
            .is_err());

        prepared.review.authorizations = incomplete.clone();
        assert!(prepared
            .approve_authorizations(&review.transaction_hash, &incomplete)
            .is_err());
        prepared.review.authorizations = review.authorizations.clone();
        prepared
            .approve_authorizations(&review.transaction_hash, &review.authorizations)
            .unwrap();
        authorize_prepared_soroban(&storage, &mut prepared, PASSCODE).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn simulation_rejects_resource_fee_above_total_fee() {
        let request =
            SorobanInvokeRequest::new(format!("{}", StrkeyContract([0; 32])), "transfer", vec![]);
        let mut response = simulation(source_auth());
        let transaction_data = transaction_data(5_001);
        response.transaction_data =
            STANDARD.encode(transaction_data.to_xdr(Limits::none()).unwrap());

        let error = assemble_reviewed_transaction(
            "main".to_owned(),
            TESTNET,
            &request,
            candidate(&request),
            response,
        )
        .unwrap_err();

        assert!(error.contains("resource fee exceeds the total transaction fee"));
    }

    #[test]
    fn detached_address_v2_expiration_is_part_of_reviewed_object() {
        let request =
            SorobanInvokeRequest::new(format!("{}", StrkeyContract([0; 32])), "transfer", vec![]);
        let public = StrkeyPublicKey::from_string(ACCOUNT).unwrap();
        let auth = address_auth(ScAddress::Account(stellar_xdr::AccountId(
            PublicKey::PublicKeyTypeEd25519(Uint256(public.0)),
        )));
        let prepared = assemble_reviewed_transaction(
            "main".to_owned(),
            TESTNET,
            &request,
            candidate(&request),
            simulation(auth),
        )
        .unwrap();

        assert_eq!(prepared.review.authorizers, vec![ACCOUNT]);
        assert_eq!(prepared.review.credential_types, vec!["address-v2"]);
        assert_eq!(
            prepared.review.authorization_expiration_ledger,
            Some(123_556)
        );
        let entries = invoke_auth_entries(&prepared.envelope).unwrap();
        let SorobanCredentials::AddressV2(credentials) = &entries[0].credentials else {
            panic!("expected AddressV2 credentials");
        };
        assert_eq!(credentials.signature_expiration_ledger, 123_556);
    }

    #[test]
    fn detached_token_transfer_authorization_validates_semantics_and_signs() {
        let root = std::env::temp_dir().join(format!(
            "fresnica-detached-token-transfer-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let storage = WalletStorage::new(&root).unwrap();
        let signer = import_secret_record("signer", TESTNET, SECRET, PASSCODE).unwrap();
        storage.save(&signer, false).unwrap();
        let token = StrkeyContract([7; 32]);
        let auth = detached_token_transfer_auth(token.clone(), OTHER_ACCOUNT, 100_000);
        let mut request = DetachedTokenTransferAuthorizationRequest::new(
            format!("{token}"),
            OTHER_ACCOUNT,
            100_000,
            detached_token_transfer_preimage(&auth, TESTNET),
        );
        request.wallet = Some("signer".to_owned());

        let prepared =
            prepare_detached_token_transfer_authorization(&storage, TESTNET, request).unwrap();
        assert_eq!(prepared.review.wallet_name, "signer");
        assert_eq!(prepared.review.authorizer, ACCOUNT);
        assert_eq!(prepared.review.token_contract_id, format!("{token}"));
        assert_eq!(prepared.review.destination, OTHER_ACCOUNT);
        assert_eq!(prepared.review.amount, 100_000);
        assert_eq!(prepared.review.nonce, 42);
        assert_eq!(prepared.review.signature_expiration_ledger, 123_999);
        prepared.assert_review_binding().unwrap();

        let signature =
            sign_detached_token_transfer_authorization(&storage, &prepared, PASSCODE).unwrap();
        assert_eq!(signature.len(), 64);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn detached_token_transfer_authorization_returns_x402_legacy_signature_bytes() {
        let root = std::env::temp_dir().join(format!(
            "fresnica-detached-token-transfer-legacy-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let storage = WalletStorage::new(&root).unwrap();
        let signer = import_secret_record("signer", TESTNET, SECRET, PASSCODE).unwrap();
        storage.save(&signer, false).unwrap();
        let token = StrkeyContract([9; 32]);
        let auth = legacy_detached_token_transfer_auth(token.clone(), OTHER_ACCOUNT, 100_000);
        let mut request = DetachedTokenTransferAuthorizationRequest::new(
            format!("{token}"),
            OTHER_ACCOUNT,
            100_000,
            detached_token_transfer_preimage(&auth, TESTNET),
        );
        request.wallet = Some("signer".to_owned());

        let prepared =
            prepare_detached_token_transfer_authorization(&storage, TESTNET, request).unwrap();
        assert_eq!(prepared.review.credential_type, "address");
        let signature =
            sign_detached_token_transfer_authorization(&storage, &prepared, PASSCODE).unwrap();
        assert_eq!(signature.len(), 64);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn detached_token_transfer_authorization_accepts_official_x402_sdk_vector() {
        const X402_AUTHOR: &str = "GCHEI4PQEFJOA27MNZRPQNLGURS6KASW76X5UZCUZIXCOJLKXYCXOR2W";
        const X402_TOKEN: &str = "CBIELTK6YBZJU5UP2WWQEUCYKLPU6AUNZ2BQ4WWFEIE3USCIHMXQDAMA";
        const X402_AUTH_ENTRY: &str = "AAAACc7gMC1ZhE0yvcqRXIID3USzP7t+3BkFHqN6vt8o7NRyKXne+SNXzwoARul7AAAAAAAAAAFQRc1ewHKado/VrQJQWFLfTwKNzoMOWsUiCbpISDsvAQAAAAh0cmFuc2ZlcgAAAAMAAAASAAAAAAAAAACORHHwIVLga+xuYvg1ZqRl5QJW/6/aZFTKLiclar4FdwAAABIAAAAAAAAAAI5EcfAhUuBr7G5i+DVmpGXlAlb/r9pkVMouJyVqvgV3AAAACgAAAAAAAAAAAAAAAAABhqAAAAAA";

        let root =
            std::env::temp_dir().join(format!("fresnica-x402-sdk-vector-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let storage = WalletStorage::new(&root).unwrap();
        let wallet = import_watch_record("x402", TESTNET, X402_AUTHOR).unwrap();
        storage.save(&wallet, false).unwrap();
        let mut request = DetachedTokenTransferAuthorizationRequest::new(
            X402_TOKEN,
            X402_AUTHOR,
            100_000,
            STANDARD.decode(X402_AUTH_ENTRY).unwrap(),
        );
        request.wallet = Some("x402".to_owned());

        let prepared =
            prepare_detached_token_transfer_authorization(&storage, TESTNET, request).unwrap();
        assert_eq!(prepared.review.wallet_name, "x402");
        assert_eq!(prepared.review.authorizer, X402_AUTHOR);
        assert_eq!(prepared.review.credential_type, "address");
        assert_eq!(prepared.review.token_contract_id, X402_TOKEN);
        assert_eq!(prepared.review.destination, X402_AUTHOR);
        assert_eq!(prepared.review.amount, 100_000);
        assert!(prepared.review.signature_expiration_ledger > 0);
        prepared.assert_review_binding().unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn detached_token_transfer_authorization_rejects_semantic_mismatch() {
        let root = std::env::temp_dir().join(format!(
            "fresnica-detached-token-transfer-mismatch-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let storage = WalletStorage::new(&root).unwrap();
        let signer = import_secret_record("signer", TESTNET, SECRET, PASSCODE).unwrap();
        storage.save(&signer, false).unwrap();
        let token = StrkeyContract([8; 32]);
        let auth = detached_token_transfer_auth(token.clone(), OTHER_ACCOUNT, 100_000);
        let mut request = DetachedTokenTransferAuthorizationRequest::new(
            format!("{token}"),
            OTHER_ACCOUNT,
            99_999,
            detached_token_transfer_preimage(&auth, TESTNET),
        );
        request.wallet = Some("signer".to_owned());

        let error =
            prepare_detached_token_transfer_authorization(&storage, TESTNET, request).unwrap_err();
        assert!(error.contains("amount 100000 does not match expected 99999"));

        let mut auth = detached_token_transfer_auth(token.clone(), OTHER_ACCOUNT, 100_000);
        auth.root_invocation.sub_invocations =
            VecM::try_from(vec![source_auth().root_invocation]).unwrap();
        let mut request = DetachedTokenTransferAuthorizationRequest::new(
            format!("{token}"),
            OTHER_ACCOUNT,
            100_000,
            detached_token_transfer_preimage(&auth, TESTNET),
        );
        request.wallet = Some("signer".to_owned());
        let error =
            prepare_detached_token_transfer_authorization(&storage, TESTNET, request).unwrap_err();
        assert!(error.contains("must not contain sub-invocations"));

        let auth = detached_token_transfer_auth(token.clone(), OTHER_ACCOUNT, 100_000);
        let mut request = DetachedTokenTransferAuthorizationRequest::new(
            format!("{token}"),
            OTHER_ACCOUNT,
            100_000,
            detached_token_transfer_preimage(&auth, "mainnet"),
        );
        request.wallet = Some("signer".to_owned());
        let error =
            prepare_detached_token_transfer_authorization(&storage, TESTNET, request).unwrap_err();
        assert!(error.contains("does not match the selected network and authorizer"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn detached_contract_authorizer_fails_closed_before_sdk_signing() {
        let request =
            SorobanInvokeRequest::new(format!("{}", StrkeyContract([0; 32])), "transfer", vec![]);
        let auth = address_auth(ScAddress::Contract(ContractId(Hash([9; 32]))));
        let mut prepared = assemble_reviewed_transaction(
            "main".to_owned(),
            TESTNET,
            &request,
            candidate(&request),
            simulation(auth),
        )
        .unwrap();
        let root = std::env::temp_dir().join(format!(
            "fresnica-soroban-contract-authorizer-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let storage = WalletStorage::new(&root).unwrap();

        let error = authorize_prepared_soroban(&storage, &mut prepared, PASSCODE).unwrap_err();
        assert!(error.contains("only Classic G accounts"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn detached_classic_authorization_uses_sdk_and_rebinds_transaction_hash() {
        let request =
            SorobanInvokeRequest::new(format!("{}", StrkeyContract([0; 32])), "transfer", vec![]);
        let public = StrkeyPublicKey::from_string(ACCOUNT).unwrap();
        let auth = address_auth(ScAddress::Account(stellar_xdr::AccountId(
            PublicKey::PublicKeyTypeEd25519(Uint256(public.0)),
        )));
        let mut prepared = assemble_reviewed_transaction(
            "main".to_owned(),
            TESTNET,
            &request,
            candidate(&request),
            simulation(auth),
        )
        .unwrap();
        let reviewed_hash = prepared.signing_transaction_hash();
        let root = std::env::temp_dir().join(format!(
            "fresnica-soroban-direct-authorizer-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let storage = WalletStorage::new(&root).unwrap();
        let signer = import_secret_record("signer", TESTNET, SECRET, PASSCODE).unwrap();
        storage.save(&signer, false).unwrap();

        authorize_prepared_soroban(&storage, &mut prepared, PASSCODE).unwrap();

        assert_ne!(prepared.signing_transaction_hash(), reviewed_hash);
        prepared.assert_review_binding().unwrap();
        let entries = invoke_auth_entries(&prepared.envelope).unwrap();
        let SorobanCredentials::AddressV2(credentials) = &entries[0].credentials else {
            panic!("expected AddressV2 credentials");
        };
        assert!(!matches!(credentials.signature, ScVal::Void));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn detached_classic_authorization_accepts_system_auth_unlock_key() {
        let request =
            SorobanInvokeRequest::new(format!("{}", StrkeyContract([0; 32])), "transfer", vec![]);
        let public = StrkeyPublicKey::from_string(ACCOUNT).unwrap();
        let auth = address_auth(ScAddress::Account(stellar_xdr::AccountId(
            PublicKey::PublicKeyTypeEd25519(Uint256(public.0)),
        )));
        let mut prepared = assemble_reviewed_transaction(
            "main".to_owned(),
            TESTNET,
            &request,
            candidate(&request),
            simulation(auth),
        )
        .unwrap();
        let root = std::env::temp_dir().join(format!(
            "fresnica-soroban-system-auth-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let storage = WalletStorage::new(&root).unwrap();
        let signer = import_secret_record("signer", TESTNET, SECRET, PASSCODE).unwrap();
        storage.save(&signer, false).unwrap();
        let enrollment = crate::prepare_system_auth_enrollment(&signer, PASSCODE).unwrap();
        let expected_slot = enrollment.slot.storage_id();
        let unlock_key = enrollment.unlock_key().to_vec();
        let provider = SystemAuthUnlockProvider::new(ACCOUNT, move |slot| {
            if slot.storage_id() != expected_slot {
                return SystemAuthRelease::Failed("unexpected system-auth slot".to_owned());
            }
            SystemAuthRelease::UnlockKey(unlock_key.clone())
        })
        .unwrap();
        authorize_prepared_soroban_with_system_auth(&storage, &mut prepared, None, &[provider])
            .unwrap();
        let entries = invoke_auth_entries(&prepared.envelope).unwrap();
        let SorobanCredentials::AddressV2(credentials) = &entries[0].credentials else {
            panic!("expected AddressV2 credentials");
        };
        assert!(!matches!(credentials.signature, ScVal::Void));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn invoke_host_function_uses_medium_ledger_threshold() {
        let request =
            SorobanInvokeRequest::new(format!("{}", StrkeyContract([0; 32])), "transfer", vec![]);
        let envelope = candidate(&request);
        let account = crate::LedgerAccountAuthorization {
            account_id: ACCOUNT.to_owned(),
            low_threshold: 1,
            medium_threshold: 2,
            high_threshold: 3,
            signers: Vec::new(),
        };
        let plan = plan_classic_ledger_authorization(&envelope, &[account]).unwrap();
        assert!(plan.requirements[0].uses.iter().any(|use_| {
            use_.threshold == AuthorizationThreshold::Medium
                && matches!(
                    use_.scope,
                    crate::AuthorizationScope::Operation {
                        kind: crate::ClassicOperationKind::InvokeHostFunction,
                        ..
                    }
                )
        }));
    }

    #[test]
    fn candidate_sequence_is_current_plus_one() {
        let request =
            SorobanInvokeRequest::new(format!("{}", StrkeyContract([0; 32])), "transfer", vec![]);
        let TransactionEnvelope::Tx(envelope) = candidate(&request) else {
            panic!("expected v1 envelope");
        };
        assert_eq!(envelope.tx.seq_num, SequenceNumber(8));
    }
}
