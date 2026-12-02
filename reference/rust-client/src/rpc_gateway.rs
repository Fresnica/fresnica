use std::str::FromStr;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use jsonrpsee_core::{client::ClientT, params::ObjectParams};
use stellar_rpc_client::{
    Client as StellarRpcClient, GetTransactionResponse, SendTransactionResponse,
    SimulateTransactionResponse,
};
use stellar_strkey::Contract as StrkeyContract;
use stellar_xdr::{
    ContractDataDurability, ContractExecutable, ContractExecutableExternalRef, Hash,
    LedgerEntryData, LedgerKey, LedgerKeyContractCode, LedgerKeyContractData, Limits, ReadXdr,
    ScSpecEntry, ScVal, TransactionEnvelope,
};

use soroban_spec_tools::contract::Spec as WasmContractSpec;

use crate::contract::{
    ContractExecutableKind, ContractExecutableObservation, ContractMetadataEntry,
};
use crate::network_passphrase;
use crate::transaction::transaction_xdr_bytes;

pub const TESTNET_RPC_URL: &str = "https://soroban-testnet.stellar.org:443";
const XDR_DEPTH_LIMIT: u32 = 500;

fn hash_hex(hash: &Hash) -> String {
    let mut output = String::with_capacity(64);
    for byte in hash.0 {
        use std::fmt::Write as _;
        write!(&mut output, "{byte:02x}").expect("writing to String cannot fail");
    }
    output
}

pub(crate) fn stellar_asset_contract_spec() -> Result<Vec<ScSpecEntry>, String> {
    let xdr = include_bytes!("../spec/stellar-asset-spec-v30.xdr");
    soroban_spec::read::parse_raw(xdr)
        .map_err(|error| format!("Unable to read Stellar Asset Contract spec: {error}"))
}

#[derive(Clone, Debug)]
pub struct RpcGateway {
    client: StellarRpcClient,
    network: String,
    network_passphrase: &'static str,
}

pub(crate) struct ContractSpecSnapshot {
    pub entries: Vec<ScSpecEntry>,
    pub executable: ContractExecutableObservation,
    pub metadata: Vec<ContractMetadataEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RpcSubmissionError {
    Rejected(String),
    Uncertain(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RpcTransactionStatus {
    NotFound,
    Success {
        ledger: Option<u64>,
    },
    Failed {
        ledger: Option<u64>,
        details: String,
    },
}

impl RpcTransactionStatus {
    pub fn is_terminal(&self) -> bool {
        !matches!(self, Self::NotFound)
    }
}

impl RpcGateway {
    pub fn new(network: &str, rpc_url: &str) -> Result<Self, String> {
        let network_passphrase = network_passphrase(network)?;
        let client = StellarRpcClient::new(rpc_url)
            .map_err(|error| format!("Invalid Stellar RPC endpoint: {error}"))?;
        Ok(Self {
            client,
            network: network.to_owned(),
            network_passphrase,
        })
    }

    pub fn network(&self) -> &str {
        &self.network
    }

    pub fn network_passphrase(&self) -> &'static str {
        self.network_passphrase
    }

    pub fn rpc_url(&self) -> &str {
        self.client.base_url()
    }

    pub async fn verify_network(&self) -> Result<(), String> {
        self.client
            .verify_network_passphrase(Some(self.network_passphrase))
            .await
            .map(|_| ())
            .map_err(|error| format!("Stellar RPC network verification failed: {error}"))
    }

    pub async fn account_sequence(&self, address: &str) -> Result<i64, String> {
        let account = self.client.get_account(address).await.map_err(|error| {
            format!("Unable to load account {address} from Stellar RPC: {error}")
        })?;
        Ok(account.seq_num.0)
    }

    pub async fn default_soroban_inclusion_fee(&self) -> Result<u32, String> {
        let stats = self
            .client
            .get_fee_stats()
            .await
            .map_err(|error| format!("Unable to load Stellar RPC fee stats: {error}"))?;
        let fee = stats
            .soroban_inclusion_fee
            .mode
            .parse::<u32>()
            .map_err(|_| "Stellar RPC returned an invalid Soroban inclusion fee".to_owned())?;
        Ok(fee.max(100))
    }

    pub(crate) async fn contract_spec_snapshot(
        &self,
        contract_id: &str,
    ) -> Result<ContractSpecSnapshot, String> {
        let executable = self.contract_executable(contract_id).await?;
        let (observation, wasm_hash) = self.resolve_contract_executable(executable).await?;
        let (entries, metadata) = match wasm_hash {
            Some(hash) => self.contract_wasm_interface(hash).await?,
            None => (stellar_asset_contract_spec()?, Vec::new()),
        };
        Ok(ContractSpecSnapshot {
            entries,
            executable: observation,
            metadata,
        })
    }

    pub(crate) async fn contract_executable_observation(
        &self,
        contract_id: &str,
    ) -> Result<ContractExecutableObservation, String> {
        let executable = self.contract_executable(contract_id).await?;
        let (observation, _) = self.resolve_contract_executable(executable).await?;
        Ok(observation)
    }

    async fn contract_executable(&self, contract_id: &str) -> Result<ContractExecutable, String> {
        let contract = StrkeyContract::from_str(contract_id)
            .map_err(|_| format!("Invalid Stellar contract address: {contract_id}"))?;
        let instance = self
            .client
            .get_contract_instance(&contract.0)
            .await
            .map_err(|error| format!("Unable to load contract {contract_id}: {error}"))?;
        Ok(instance.executable)
    }

    async fn resolve_contract_executable(
        &self,
        executable: ContractExecutable,
    ) -> Result<(ContractExecutableObservation, Option<Hash>), String> {
        match executable {
            ContractExecutable::StellarAsset => Ok((
                ContractExecutableObservation {
                    kind: ContractExecutableKind::StellarAsset,
                    wasm_hash: None,
                },
                None,
            )),
            ContractExecutable::Wasm(hash) => Ok((
                ContractExecutableObservation {
                    kind: ContractExecutableKind::Wasm,
                    wasm_hash: Some(hash_hex(&hash)),
                },
                Some(hash),
            )),
            ContractExecutable::ExternalRef(reference) => {
                let hash = self.resolve_external_ref_wasm_hash(&reference).await?;
                Ok((
                    ContractExecutableObservation {
                        kind: ContractExecutableKind::ExternalRef,
                        wasm_hash: Some(hash_hex(&hash)),
                    },
                    Some(hash),
                ))
            }
        }
    }

    async fn contract_wasm_interface(
        &self,
        hash: Hash,
    ) -> Result<(Vec<ScSpecEntry>, Vec<ContractMetadataEntry>), String> {
        let wasm = self.contract_wasm(hash).await?;
        let parsed = WasmContractSpec::new(&wasm)
            .map_err(|error| format!("Unable to parse contract interface: {error}"))?;
        let metadata = parsed
            .meta
            .iter()
            .map(ContractMetadataEntry::from_xdr)
            .collect();
        Ok((parsed.spec, metadata))
    }

    async fn contract_wasm(&self, hash: Hash) -> Result<Vec<u8>, String> {
        let key = LedgerKey::ContractCode(LedgerKeyContractCode { hash });
        let response = self
            .client
            .get_ledger_entries(&[key])
            .await
            .map_err(|error| format!("Unable to load contract Wasm from Stellar RPC: {error}"))?;
        let entry = response
            .entries
            .unwrap_or_default()
            .into_iter()
            .next()
            .ok_or_else(|| "Contract Wasm was not found".to_owned())?;
        match LedgerEntryData::from_xdr_base64(&entry.xdr, Limits::depth(XDR_DEPTH_LIMIT))
            .map_err(|error| format!("Unable to decode contract Wasm ledger entry: {error}"))?
        {
            LedgerEntryData::ContractCode(entry) => Ok(entry.code.into()),
            _ => Err("Contract Wasm lookup returned the wrong ledger-entry type".to_owned()),
        }
    }

    async fn resolve_external_ref_wasm_hash(
        &self,
        reference: &ContractExecutableExternalRef,
    ) -> Result<Hash, String> {
        let key = LedgerKey::ContractData(LedgerKeyContractData {
            contract: reference.executable_owner.clone(),
            key: ScVal::ExecutableTag(reference.tag.clone()),
            durability: ContractDataDurability::Persistent,
        });
        let response = self
            .client
            .get_ledger_entries(&[key])
            .await
            .map_err(|error| format!("Unable to load contract executable reference: {error}"))?;
        let entry = response
            .entries
            .unwrap_or_default()
            .into_iter()
            .next()
            .ok_or_else(|| "Contract executable reference was not found".to_owned())?;
        match LedgerEntryData::from_xdr_base64(&entry.xdr, Limits::depth(XDR_DEPTH_LIMIT))
            .map_err(|error| format!("Unable to decode contract executable reference: {error}"))?
        {
            LedgerEntryData::ContractData(data) => match data.val {
                ScVal::Bytes(bytes) => {
                    let hash: [u8; 32] = bytes.as_slice().try_into().map_err(|_| {
                        "Contract executable reference is not a 32-byte Wasm hash".to_owned()
                    })?;
                    Ok(Hash(hash))
                }
                _ => Err("Contract executable reference is not a Wasm hash".to_owned()),
            },
            _ => {
                Err("Contract executable reference returned the wrong ledger-entry type".to_owned())
            }
        }
    }

    pub async fn simulate_transaction(
        &self,
        envelope: &TransactionEnvelope,
    ) -> Result<SimulateTransactionResponse, String> {
        // The official client currently exposes record mode but not RPC's transitional
        // `useUpgradedAuth` flag. Fresnica accepts either Address or AddressV2 entries
        // returned by the server and keeps the SDK/Core signing contract version-neutral.
        self.client
            .simulate_transaction_envelope(envelope, None)
            .await
            .map_err(|error| format!("Stellar RPC simulation failed: {error}"))
    }

    pub async fn submit_transaction(
        &self,
        envelope: &TransactionEnvelope,
    ) -> Result<String, RpcSubmissionError> {
        let transaction = transaction_xdr_bytes(envelope)
            .map_err(|error| RpcSubmissionError::Rejected(error.to_string()))?;
        let mut params = ObjectParams::new();
        params
            .insert("transaction", STANDARD.encode(transaction))
            .map_err(|error| RpcSubmissionError::Rejected(error.to_string()))?;

        let response: SendTransactionResponse = self
            .client
            .client()
            .request("sendTransaction", params)
            .await
            .map_err(|error| RpcSubmissionError::Uncertain(error.to_string()))?;

        match response.status.as_str() {
            "PENDING" | "DUPLICATE" => Ok(response.hash),
            "ERROR" => Err(RpcSubmissionError::Rejected(
                response
                    .error_result_xdr
                    .unwrap_or_else(|| "Stellar RPC rejected the transaction".to_owned()),
            )),
            "TRY_AGAIN_LATER" => Err(RpcSubmissionError::Rejected(
                "Stellar RPC did not accept the transaction; try again later".to_owned(),
            )),
            other => Err(RpcSubmissionError::Rejected(format!(
                "Unsupported Stellar RPC submission status: {other}"
            ))),
        }
    }

    pub async fn transaction_status(&self, tx_hash: &str) -> Result<RpcTransactionStatus, String> {
        let hash = Hash::from_str(tx_hash)
            .map_err(|_| format!("Invalid Stellar transaction hash: {tx_hash}"))?;
        let response = self
            .client
            .get_transaction(&hash)
            .await
            .map_err(|error| format!("Unable to reconcile transaction {tx_hash}: {error}"))?;
        normalize_transaction_status(response)
    }
}

fn normalize_transaction_status(
    response: GetTransactionResponse,
) -> Result<RpcTransactionStatus, String> {
    let ledger = response.ledger.map(u64::from);
    match response.status.as_str() {
        "NOT_FOUND" => Ok(RpcTransactionStatus::NotFound),
        "SUCCESS" => Ok(RpcTransactionStatus::Success { ledger }),
        "FAILED" => Ok(RpcTransactionStatus::Failed {
            ledger,
            details: response
                .result
                .map(|result| format!("{result:?}"))
                .unwrap_or_else(|| "Stellar RPC reported transaction failure".to_owned()),
        }),
        other => Err(format!(
            "Unsupported Stellar RPC transaction status: {other}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rpc_gateway_rejects_unknown_network_before_endpoint_use() {
        assert!(RpcGateway::new("private", "https://rpc.example").is_err());
    }

    #[test]
    fn rpc_transaction_status_terminal_classification_is_explicit() {
        assert!(!RpcTransactionStatus::NotFound.is_terminal());
        assert!(RpcTransactionStatus::Success { ledger: Some(1) }.is_terminal());
        assert!(RpcTransactionStatus::Failed {
            ledger: None,
            details: "failed".to_owned(),
        }
        .is_terminal());
    }
}
