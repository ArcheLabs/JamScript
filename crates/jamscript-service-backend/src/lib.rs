//! Multi-Service backend state and identity boundaries.
//!
//! The backend owns routing and materialized state, while JAM remains the
//! authority for canonical commitments.  This crate intentionally does not
//! embed a generated application: artifacts are registered per Service and a
//! daemon can route many Services without being rebuilt.

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use bounded_collections::{BoundedVec, ConstU32};
use jam_codec::Decode as JamDecode;
use jam_program_blob_common::ProgramBlob;
use jamscript_deployment::{ErrorCode, JsonRpcTransport};
use parity_scale_codec::Decode as ScaleDecode;
use parity_scale_codec::Encode as ScaleEncode;
use polkavm::{
    BackendKind, CallError as PvmCallError, Config as PvmConfig, Engine, GasMeteringKind, Linker,
    MemoryAccessError, Module, ModuleConfig, Reg,
};
use rocksdb::{
    ColumnFamilyDescriptor, Direction, IteratorMode, Options, WriteBatch, WriteOptions, DB,
};
use serde_json::{json, Value};
use service_runtime_core::{
    BackendMetadataV1, ExecutionContext, GuestFaultCodeV1, GuestFaultRecordV1, GuestFaultStageV1,
    RuntimeRefineInputV1, RuntimeRefineOutputV1, ServiceApplication, ServiceKeyV1,
    StateAccessError, StateAccessPlanV1, StateDiffV1, StateQueryResponseV1, StateRecoveryV1,
    StateRoot, WireError, EMPTY_STATE_ROOT_V1, GUEST_FAULT_RECORD_V1_LEN, MAX_RECOVERY_BYTES,
    RECOVERY_FORMAT_VERSION,
};
use service_runtime_host::{
    FullStateProvider, MaterializedServiceStateProvider, ProviderError, ServiceStateProvider,
};
use service_runtime_state::FullState;
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fmt,
    fs::{self, OpenOptions},
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Condvar, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const BACKEND_PROTOCOL_VERSION_V1: u32 = 1;
pub const MAX_PVM_ARTIFACT_BYTES: usize = 16 * 1024 * 1024;
// MiniJAM's pinned Stage-1 work-item refine ceiling is 1B gas. The local
// PolkaVM meter uses a different tariff, but must not impose the unrelated
// 5M service fee floor as a transaction execution limit.
const PVM_PREFLIGHT_GAS_LIMIT: i64 = 1_000_000_000;
pub const BACKEND_DB_SCHEMA_VERSION_V1: u32 = 1;
pub const BACKEND_DB_CF_META: &str = "meta";
pub const BACKEND_DB_CF_SERVICES: &str = "services";
pub const BACKEND_DB_CF_HEADS: &str = "heads";
pub const BACKEND_DB_CF_STATE: &str = "state";
pub const BACKEND_DB_CF_TRANSITIONS: &str = "transitions";
const MINIJAM_STATE_VALUE_MAX_BYTES: u32 = 1_048_576;
type MiniJamStateValue = BoundedVec<u8, ConstU32<MINIJAM_STATE_VALUE_MAX_BYTES>>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ArtifactFormat {
    JamScriptPvmV1,
}

impl ArtifactFormat {
    pub const WIRE_NAME: &'static str = "jamscript-pvm-v1";

    fn parse(value: &str) -> Result<Self, BackendError> {
        (value == Self::WIRE_NAME)
            .then_some(Self::JamScriptPvmV1)
            .ok_or_else(|| BackendError::Rpc("unsupported artifact format".into()))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ApplicationArtifactRef {
    pub digest: StateRoot,
    pub format: ArtifactFormat,
}

/// Content-addressed artifact storage. The backend only accepts bytes after
/// verifying their digest and re-verifies persisted bytes on every load so a
/// damaged volume cannot silently select a different Service program.
pub trait ArtifactStore: Send + Sync {
    fn put_verified(&self, digest: StateRoot, bytes: &[u8]) -> Result<usize, BackendError>;
    fn get_verified(&self, digest: StateRoot) -> Result<Vec<u8>, BackendError>;
    fn contains(&self, digest: StateRoot) -> Result<bool, BackendError>;
    fn root(&self) -> Option<&Path> {
        None
    }
}

#[derive(Clone, Debug)]
pub struct DiskArtifactStore {
    root: PathBuf,
}

impl DiskArtifactStore {
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, BackendError> {
        let root = root.into();
        fs::create_dir_all(&root)
            .map_err(|error| BackendError::ArtifactStore(error.to_string()))?;
        Ok(Self { root })
    }

    fn path(&self, digest: &StateRoot) -> PathBuf {
        self.root.join(hash_hex(digest)).with_extension("pvm")
    }
}

impl ArtifactStore for DiskArtifactStore {
    fn put_verified(&self, digest: StateRoot, bytes: &[u8]) -> Result<usize, BackendError> {
        if bytes.is_empty() || bytes.len() > MAX_PVM_ARTIFACT_BYTES {
            return Err(BackendError::ArtifactTooLarge);
        }
        if service_runtime_core::blake2_256(bytes) != digest {
            return Err(BackendError::ArtifactDigestMismatch);
        }
        let target = self.path(&digest);
        if target.exists() {
            let existing = fs::read(&target)
                .map_err(|error| BackendError::ArtifactStore(error.to_string()))?;
            if service_runtime_core::blake2_256(&existing) != digest {
                return Err(BackendError::ArtifactCorrupt);
            }
            return Ok(existing.len());
        }
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let temp = self
            .root
            .join(format!(".{}.{}.tmp", hash_hex(&digest), stamp));
        let result = (|| -> Result<usize, BackendError> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp)
                .map_err(|error| BackendError::ArtifactStore(error.to_string()))?;
            file.write_all(bytes)
                .and_then(|_| file.sync_all())
                .map_err(|error| BackendError::ArtifactStore(error.to_string()))?;
            match fs::rename(&temp, &target) {
                Ok(()) => Ok(bytes.len()),
                Err(_error) if target.exists() => {
                    let existing = fs::read(&target).map_err(|read_error| {
                        BackendError::ArtifactStore(read_error.to_string())
                    })?;
                    if service_runtime_core::blake2_256(&existing) != digest {
                        return Err(BackendError::ArtifactCorrupt);
                    }
                    Ok(existing.len())
                }
                Err(error) => Err(BackendError::ArtifactStore(error.to_string())),
            }
        })();
        let _ = fs::remove_file(&temp);
        result
    }

    fn get_verified(&self, digest: StateRoot) -> Result<Vec<u8>, BackendError> {
        let bytes = fs::read(self.path(&digest)).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                BackendError::ArtifactNotFound
            } else {
                BackendError::ArtifactStore(error.to_string())
            }
        })?;
        if bytes.len() > MAX_PVM_ARTIFACT_BYTES {
            return Err(BackendError::ArtifactTooLarge);
        }
        if service_runtime_core::blake2_256(&bytes) != digest {
            return Err(BackendError::ArtifactCorrupt);
        }
        Ok(bytes)
    }

    fn contains(&self, digest: StateRoot) -> Result<bool, BackendError> {
        match self.get_verified(digest) {
            Ok(_) => Ok(true),
            Err(BackendError::ArtifactNotFound) => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn root(&self) -> Option<&Path> {
        Some(&self.root)
    }
}

#[derive(Clone, Debug)]
pub struct DiskBackendStore {
    root: PathBuf,
    registry_path: PathBuf,
    recovery_path: PathBuf,
}

#[derive(serde::Deserialize, serde::Serialize)]
struct PersistedServiceRecord {
    version: u32,
    service_id: u32,
    service_key: String,
    code_hash: String,
    abi_version: u32,
    artifact_digest: String,
    artifact_format: String,
    manifest_digest: Option<String>,
    registered_at: Option<u64>,
    #[serde(default)]
    network_domain: Option<String>,
}

impl DiskBackendStore {
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, BackendError> {
        let root = root.into();
        fs::create_dir_all(&root)
            .map_err(|error| BackendError::ArtifactStore(error.to_string()))?;
        Ok(Self {
            registry_path: root.join("registry.json"),
            recovery_path: root.join("recovery.log"),
            root,
        })
    }

    pub fn artifact_store(&self) -> Result<DiskArtifactStore, BackendError> {
        DiskArtifactStore::new(self.root.join("artifacts"))
    }

    pub fn recovery_path(&self) -> &Path {
        &self.recovery_path
    }

    pub fn load_registry(&self) -> Result<ServiceRegistry, BackendError> {
        let bytes = match fs::read(&self.registry_path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ServiceRegistry::default())
            }
            Err(error) => return Err(BackendError::ArtifactStore(error.to_string())),
        };
        let records: Vec<PersistedServiceRecord> = serde_json::from_slice(&bytes)
            .map_err(|error| BackendError::ArtifactStore(error.to_string()))?;
        let mut registry = ServiceRegistry::default();
        for record in records {
            registry.register(ServiceRecord {
                service_id: record.service_id,
                service_key: ServiceKeyV1::new(parse_hash(&record.service_key)?),
                code_hash: parse_hash(&record.code_hash)?,
                abi_version: record.abi_version,
                application_artifact: ApplicationArtifactRef {
                    digest: parse_hash(&record.artifact_digest)?,
                    format: ArtifactFormat::parse(&record.artifact_format)?,
                },
                deployment: DeploymentMetadata {
                    manifest_digest: record
                        .manifest_digest
                        .as_deref()
                        .map(parse_hash)
                        .transpose()?,
                    registered_at: record.registered_at,
                    network_domain: record
                        .network_domain
                        .as_deref()
                        .map(parse_hash)
                        .transpose()?,
                },
            })?;
        }
        Ok(registry)
    }

    pub fn persist_registry(&self, registry: &ServiceRegistry) -> Result<(), BackendError> {
        let records = registry
            .iter()
            .map(|record| PersistedServiceRecord {
                version: BACKEND_DB_SCHEMA_VERSION_V1,
                service_id: record.service_id,
                service_key: hash_hex(record.service_key.as_bytes()),
                code_hash: hash_hex(&record.code_hash),
                abi_version: record.abi_version,
                artifact_digest: hash_hex(&record.application_artifact.digest),
                artifact_format: ArtifactFormat::WIRE_NAME.into(),
                manifest_digest: record
                    .deployment
                    .manifest_digest
                    .map(|hash| hash_hex(&hash)),
                registered_at: record.deployment.registered_at,
                network_domain: record.deployment.network_domain.map(|hash| hash_hex(&hash)),
            })
            .collect::<Vec<_>>();
        let bytes = serde_json::to_vec_pretty(&records)
            .map_err(|error| BackendError::ArtifactStore(error.to_string()))?;
        let temp = self.registry_path.with_extension("json.tmp");
        fs::write(&temp, bytes)
            .and_then(|_| fs::rename(&temp, &self.registry_path))
            .map_err(|error| BackendError::ArtifactStore(error.to_string()))
    }
}

#[derive(Clone)]
pub struct BackendDatabase {
    root: PathBuf,
    db: Arc<DB>,
    transition_retention: u64,
}

#[derive(serde::Deserialize, serde::Serialize)]
struct PersistedHead {
    version: u32,
    service_id: u32,
    service_key: String,
    sequence: u64,
    managed_state_root: String,
    finalized_block_hash: Option<String>,
    finalized_block_number: Option<u32>,
    finalized_slot: Option<u32>,
}

impl BackendDatabase {
    /// Open the v1 durable backend database. The database owns the canonical
    /// registry, per-Service KV, heads, and finalized transition journal.
    /// RocksDB's process lock makes a second backend using this directory fail
    /// before it can serve requests.
    pub fn open(root: impl Into<PathBuf>, genesis_hash: StateRoot) -> Result<Self, BackendError> {
        let root = root.into();
        fs::create_dir_all(&root).map_err(|error| BackendError::Database(error.to_string()))?;
        let mut options = Options::default();
        options.create_if_missing(true);
        options.create_missing_column_families(true);
        let descriptors = [
            BACKEND_DB_CF_META,
            BACKEND_DB_CF_SERVICES,
            BACKEND_DB_CF_HEADS,
            BACKEND_DB_CF_STATE,
            BACKEND_DB_CF_TRANSITIONS,
        ]
        .into_iter()
        .map(|name| ColumnFamilyDescriptor::new(name, Options::default()));
        let db = DB::open_cf_descriptors(&options, &root, descriptors).map_err(|error| {
            let message = error.to_string();
            if message.to_ascii_lowercase().contains("lock") {
                BackendError::DatabaseInUse(message)
            } else {
                BackendError::Database(message)
            }
        })?;
        let database = Self {
            root,
            db: Arc::new(db),
            transition_retention: env::var("JAMSCRIPT_BACKEND_TRANSITION_RETENTION")
                .ok()
                .and_then(|value| value.parse().ok())
                .filter(|value| *value > 0)
                .unwrap_or(4096),
        };
        database.initialize_meta(genesis_hash)?;
        Ok(database)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn cf(&self, name: &str) -> Result<&rocksdb::ColumnFamily, BackendError> {
        self.db
            .cf_handle(name)
            .ok_or_else(|| BackendError::Database(format!("missing column family {name}")))
    }

    fn initialize_meta(&self, genesis_hash: StateRoot) -> Result<(), BackendError> {
        let meta = self.cf(BACKEND_DB_CF_META)?;
        let schema_key = b"schema_version";
        match self
            .db
            .get_cf(meta, schema_key)
            .map_err(|error| BackendError::Database(error.to_string()))?
        {
            Some(bytes) => {
                let stored = u32::from_be_bytes(
                    bytes
                        .as_slice()
                        .try_into()
                        .map_err(|_| BackendError::SchemaMismatch)?,
                );
                if stored != BACKEND_DB_SCHEMA_VERSION_V1 {
                    return Err(BackendError::SchemaMismatch);
                }
                let stored_genesis = self
                    .db
                    .get_cf(meta, b"genesis_hash")
                    .map_err(|error| BackendError::Database(error.to_string()))?
                    .ok_or(BackendError::GenesisMismatch)?;
                if stored_genesis.as_slice() != genesis_hash.as_slice() {
                    return Err(BackendError::GenesisMismatch);
                }
            }
            None => {
                let mut batch = WriteBatch::default();
                batch.put_cf(meta, schema_key, BACKEND_DB_SCHEMA_VERSION_V1.to_be_bytes());
                batch.put_cf(meta, b"genesis_hash", genesis_hash);
                batch.put_cf(
                    meta,
                    b"created_by_version",
                    format!("jamscript-backend-v{BACKEND_PROTOCOL_VERSION_V1}").as_bytes(),
                );
                let mut options = WriteOptions::default();
                options.set_sync(true);
                self.db
                    .write_opt(batch, &options)
                    .map_err(|error| BackendError::Database(error.to_string()))?;
            }
        }
        Ok(())
    }

    pub fn load_registry(
        &self,
    ) -> Result<(ServiceRegistry, std::collections::BTreeSet<u32>), BackendError> {
        let cf = self.cf(BACKEND_DB_CF_SERVICES)?;
        let mut registry = ServiceRegistry::default();
        let mut corrupt = std::collections::BTreeSet::new();
        for item in self.db.iterator_cf(cf, IteratorMode::Start) {
            let (key, value) = item.map_err(|error| BackendError::Database(error.to_string()))?;
            let service_id = key
                .as_ref()
                .try_into()
                .map(u32::from_be_bytes)
                .map_err(|_| BackendError::Database("malformed service record key".into()))?;
            match decode_service_record(&value) {
                Ok(record) => {
                    if record.service_id != service_id || registry.register(record).is_err() {
                        corrupt.insert(service_id);
                    }
                }
                Err(BackendError::SchemaMismatch) => return Err(BackendError::SchemaMismatch),
                Err(_) => {
                    corrupt.insert(service_id);
                }
            }
        }
        Ok((registry, corrupt))
    }

    pub fn persist_service(&self, record: &ServiceRecord) -> Result<(), BackendError> {
        let cf = self.cf(BACKEND_DB_CF_SERVICES)?;
        let key = record.service_id.to_be_bytes();
        let value = encode_service_record(record)?;
        let mut options = WriteOptions::default();
        options.set_sync(true);
        self.db
            .put_cf_opt(cf, key, value, &options)
            .map_err(|error| BackendError::Database(error.to_string()))
    }

    pub fn load_service_snapshot(
        &self,
        service_id: u32,
        service_key: ServiceKeyV1,
    ) -> Result<(u64, StateRoot, FullState, Option<FinalizedContextV1>), BackendError> {
        let head_cf = self.cf(BACKEND_DB_CF_HEADS)?;
        let (sequence, root, context) = match self
            .db
            .get_cf(head_cf, service_id.to_be_bytes())
            .map_err(|error| BackendError::Database(error.to_string()))?
        {
            Some(bytes) => {
                let head: PersistedHead = serde_json::from_slice(&bytes)
                    .map_err(|_| BackendError::ServiceStateCorrupt(service_id))?;
                if head.version != BACKEND_DB_SCHEMA_VERSION_V1 {
                    return Err(BackendError::SchemaMismatch);
                }
                let stored_service_key = parse_hash(&head.service_key)
                    .map_err(|_| BackendError::ServiceStateCorrupt(service_id))?;
                if head.service_id != service_id || stored_service_key != *service_key.as_bytes() {
                    return Err(BackendError::ServiceStateCorrupt(service_id));
                }
                let context = match (
                    head.finalized_block_hash,
                    head.finalized_block_number,
                    head.finalized_slot,
                ) {
                    (Some(block_hash), Some(block_number), Some(slot)) => {
                        Some(FinalizedContextV1 {
                            block_hash: parse_hash(&block_hash)
                                .map_err(|_| BackendError::ServiceStateCorrupt(service_id))?,
                            block_number,
                            state_root: [0; 32],
                            slot,
                        })
                    }
                    (None, None, None) => None,
                    _ => return Err(BackendError::ServiceStateCorrupt(service_id)),
                };
                (
                    head.sequence,
                    parse_hash(&head.managed_state_root)
                        .map_err(|_| BackendError::ServiceStateCorrupt(service_id))?,
                    context,
                )
            }
            None => (0, EMPTY_STATE_ROOT_V1, None),
        };
        let state_cf = self.cf(BACKEND_DB_CF_STATE)?;
        let prefix = service_id.to_be_bytes();
        let mut pairs = Vec::new();
        for item in self
            .db
            .iterator_cf(state_cf, IteratorMode::From(&prefix, Direction::Forward))
        {
            let (key, value) = item.map_err(|error| BackendError::Database(error.to_string()))?;
            if !key.starts_with(&prefix) {
                break;
            }
            pairs.push((key[prefix.len()..].to_vec(), value.to_vec()));
        }
        let state = FullState::from_pairs(pairs)
            .map_err(|_| BackendError::ServiceStateCorrupt(service_id))?;
        if state.root() != root {
            return Err(BackendError::ServiceStateCorrupt(service_id));
        }
        Ok((sequence, root, state, context))
    }

    /// Persist a complete finalized transition in one synced batch. The
    /// state CF is the durable source; the transition record is an audit trail
    /// and the head is the single durable read root.
    pub fn commit_transition(
        &self,
        service_id: u32,
        service_key: ServiceKeyV1,
        sequence: u64,
        output: &RuntimeRefineOutputV1,
        diff: &StateDiffV1,
        finalized_context: Option<&FinalizedContextV1>,
    ) -> Result<(), BackendError> {
        let head_cf = self.cf(BACKEND_DB_CF_HEADS)?;
        let state_cf = self.cf(BACKEND_DB_CF_STATE)?;
        let transitions_cf = self.cf(BACKEND_DB_CF_TRANSITIONS)?;
        let head = PersistedHead {
            version: BACKEND_DB_SCHEMA_VERSION_V1,
            service_id,
            service_key: hash_hex(service_key.as_bytes()),
            sequence,
            managed_state_root: hash_hex(&output.new_root),
            finalized_block_hash: finalized_context.map(|context| hash_hex(&context.block_hash)),
            finalized_block_number: finalized_context.map(|context| context.block_number),
            finalized_slot: finalized_context.map(|context| context.slot),
        };
        let head_bytes =
            serde_json::to_vec(&head).map_err(|error| BackendError::Database(error.to_string()))?;
        let transition_key_bytes = transition_key(service_id, sequence);
        let transition = RecoveryEnvelopeV1 {
            service_id,
            service_key,
            output: output.clone(),
        }
        .encode()?;
        let mut batch = WriteBatch::default();
        for change in &diff.changes {
            let mut key = Vec::with_capacity(4 + change.key.len());
            key.extend_from_slice(&service_id.to_be_bytes());
            key.extend_from_slice(&change.key);
            match &change.value {
                Some(value) => batch.put_cf(state_cf, key, value),
                None => batch.delete_cf(state_cf, key),
            }
        }
        batch.put_cf(head_cf, service_id.to_be_bytes(), head_bytes);
        batch.put_cf(transitions_cf, transition_key_bytes, transition);
        if sequence > self.transition_retention {
            batch.delete_cf(
                transitions_cf,
                transition_key(service_id, sequence - self.transition_retention),
            );
        }
        let mut options = WriteOptions::default();
        options.set_sync(true);
        self.db
            .write_opt(batch, &options)
            .map_err(|error| BackendError::Database(error.to_string()))
    }
}

fn transition_key(service_id: u32, sequence: u64) -> [u8; 12] {
    let mut key = [0u8; 12];
    key[..4].copy_from_slice(&service_id.to_be_bytes());
    key[4..].copy_from_slice(&sequence.to_be_bytes());
    key
}

fn encode_service_record(record: &ServiceRecord) -> Result<Vec<u8>, BackendError> {
    serde_json::to_vec(&PersistedServiceRecord {
        version: BACKEND_DB_SCHEMA_VERSION_V1,
        service_id: record.service_id,
        service_key: hash_hex(record.service_key.as_bytes()),
        code_hash: hash_hex(&record.code_hash),
        abi_version: record.abi_version,
        artifact_digest: hash_hex(&record.application_artifact.digest),
        artifact_format: ArtifactFormat::WIRE_NAME.into(),
        manifest_digest: record
            .deployment
            .manifest_digest
            .map(|hash| hash_hex(&hash)),
        registered_at: record.deployment.registered_at,
        network_domain: record.deployment.network_domain.map(|hash| hash_hex(&hash)),
    })
    .map_err(|error| BackendError::Database(error.to_string()))
}

fn decode_service_record(bytes: &[u8]) -> Result<ServiceRecord, BackendError> {
    let record: PersistedServiceRecord =
        serde_json::from_slice(bytes).map_err(|error| BackendError::Database(error.to_string()))?;
    if record.version != BACKEND_DB_SCHEMA_VERSION_V1 {
        return Err(BackendError::SchemaMismatch);
    }
    Ok(ServiceRecord {
        service_id: record.service_id,
        service_key: ServiceKeyV1::new(parse_hash(&record.service_key)?),
        code_hash: parse_hash(&record.code_hash)?,
        abi_version: record.abi_version,
        application_artifact: ApplicationArtifactRef {
            digest: parse_hash(&record.artifact_digest)?,
            format: ArtifactFormat::parse(&record.artifact_format)?,
        },
        deployment: DeploymentMetadata {
            manifest_digest: record
                .manifest_digest
                .as_deref()
                .map(parse_hash)
                .transpose()?,
            registered_at: record.registered_at,
            network_domain: record
                .network_domain
                .as_deref()
                .map(parse_hash)
                .transpose()?,
        },
    })
}

#[derive(Clone, Debug, Eq, PartialEq, Default)]
pub struct DeploymentMetadata {
    pub manifest_digest: Option<StateRoot>,
    pub registered_at: Option<u64>,
    pub network_domain: Option<StateRoot>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServiceRecord {
    pub service_id: u32,
    pub service_key: ServiceKeyV1,
    pub code_hash: StateRoot,
    pub abi_version: u32,
    pub application_artifact: ApplicationArtifactRef,
    pub deployment: DeploymentMetadata,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RegistryError {
    ServiceIdAlreadyBound,
    ServiceKeyAlreadyBound,
    ServiceIdKeyMismatch,
    UnknownServiceId,
    UnknownServiceKey,
}

#[derive(Clone, Debug, Default)]
pub struct ServiceRegistry {
    by_id: BTreeMap<u32, ServiceRecord>,
    by_key: BTreeMap<ServiceKeyV1, u32>,
}

impl ServiceRegistry {
    pub fn register(&mut self, record: ServiceRecord) -> Result<(), RegistryError> {
        if let Some(existing) = self.by_id.get(&record.service_id) {
            if existing.service_key != record.service_key {
                return Err(RegistryError::ServiceIdAlreadyBound);
            }
            // Code/artifact upgrades preserve the chain identity. The key is
            // the immutable binding that prevents accidental cross-routing.
            self.by_id.insert(record.service_id, record);
            return Ok(());
        }
        if let Some(existing_id) = self.by_key.get(&record.service_key) {
            if *existing_id != record.service_id {
                return Err(RegistryError::ServiceKeyAlreadyBound);
            }
            return Err(RegistryError::ServiceIdKeyMismatch);
        }
        self.by_key.insert(record.service_key, record.service_id);
        self.by_id.insert(record.service_id, record);
        Ok(())
    }

    pub fn get(&self, service_id: u32) -> Result<&ServiceRecord, RegistryError> {
        self.by_id
            .get(&service_id)
            .ok_or(RegistryError::UnknownServiceId)
    }

    pub fn get_by_key(&self, service_key: ServiceKeyV1) -> Result<&ServiceRecord, RegistryError> {
        let service_id = self
            .by_key
            .get(&service_key)
            .ok_or(RegistryError::UnknownServiceKey)?;
        self.get(*service_id)
    }

    pub fn resolve_key(&self, service_id: u32) -> Result<ServiceKeyV1, RegistryError> {
        Ok(self.get(service_id)?.service_key)
    }

    pub fn iter(&self) -> impl Iterator<Item = &ServiceRecord> {
        self.by_id.values()
    }

    pub fn len(&self) -> usize {
        self.by_id.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct WorkKey {
    pub service_id: u32,
    pub package_hash: StateRoot,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlannerRequest {
    pub actions: Vec<Vec<u8>>,
}

#[derive(Clone, Debug, Eq, PartialEq, Default)]
pub struct PlannerResult {
    pub local_access_keys: Vec<Vec<u8>>,
    pub external_access_keys: BTreeMap<u32, Vec<Vec<u8>>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PlannerError {
    InvalidArtifact,
    ApplicationRejected,
    Backend,
}

/// Portable planner boundary. A deployed artifact is bound to a Service at
/// registration time and can be swapped/upgraded without recompiling this
/// daemon. Production uses the linked PVM implementation below.
pub trait ApplicationPlanner: Send + Sync {
    fn artifact_digest(&self) -> StateRoot;
    fn plan(&self, request: &PlannerRequest) -> Result<PlannerResult, PlannerError>;

    /// Optional execution half of a portable application artifact. Planners
    /// that only support access discovery can keep the default and will be
    /// rejected when a work builder tries to execute them.
    fn execute(
        &self,
        _context: &mut ExecutionContext<'_>,
        _input: &[u8],
    ) -> Result<(), StateAccessError> {
        Err(StateAccessError::Backend)
    }
}

/// A loader turns a registered portable PVM artifact into a planner/runtime
/// binding without compiling the backend daemon for a new Service.
pub trait ApplicationArtifactLoader: Send + Sync {
    fn load(
        &self,
        artifact: &ApplicationArtifactRef,
    ) -> Result<Arc<dyn ApplicationPlanner>, PlannerError>;

    fn metadata(
        &self,
        _artifact: &ApplicationArtifactRef,
    ) -> Result<Option<BackendMetadataV1>, PlannerError> {
        Ok(None)
    }

    fn canonical_code_hash(
        &self,
        _artifact: &ApplicationArtifactRef,
    ) -> Result<Option<StateRoot>, PlannerError> {
        Ok(None)
    }
}

/// The only production artifact loader. It executes linked PolkaVM bytes
/// directly and never invokes rustc, Cargo, LLVM, ScriptC, or a generated
/// source file at request time.
#[derive(Clone)]
pub struct PvmArtifactLoader {
    store: Arc<dyn ArtifactStore>,
}

impl PvmArtifactLoader {
    pub fn new(store: Arc<dyn ArtifactStore>) -> Self {
        Self { store }
    }

    pub fn load_pvm(
        &self,
        artifact: &ApplicationArtifactRef,
    ) -> Result<Arc<PvmApplication>, BackendError> {
        let bytes = self.store.get_verified(artifact.digest)?;
        let canonical_code_hash = canonical_pvm_code_hash(&bytes)?;
        let application = PvmApplication {
            artifact_digest: artifact.digest,
            bytes: Arc::new(bytes),
            canonical_code_hash,
        };
        Ok(Arc::new(application))
    }
}

impl ApplicationArtifactLoader for PvmArtifactLoader {
    fn load(
        &self,
        artifact: &ApplicationArtifactRef,
    ) -> Result<Arc<dyn ApplicationPlanner>, PlannerError> {
        if artifact.format != ArtifactFormat::JamScriptPvmV1 {
            return Err(PlannerError::InvalidArtifact);
        }
        self.load_pvm(artifact)
            .map(|application| application as Arc<dyn ApplicationPlanner>)
            .map_err(|_| PlannerError::InvalidArtifact)
    }

    fn metadata(
        &self,
        artifact: &ApplicationArtifactRef,
    ) -> Result<Option<BackendMetadataV1>, PlannerError> {
        self.load_pvm(artifact)
            .and_then(|application| application.metadata())
            .map(Some)
            .map_err(|_| PlannerError::InvalidArtifact)
    }

    fn canonical_code_hash(
        &self,
        artifact: &ApplicationArtifactRef,
    ) -> Result<Option<StateRoot>, PlannerError> {
        self.load_pvm(artifact)
            .map(|application| Some(application.canonical_code_hash()))
            .map_err(|_| PlannerError::InvalidArtifact)
    }
}

pub struct PvmApplication {
    artifact_digest: StateRoot,
    bytes: Arc<Vec<u8>>,
    pub canonical_code_hash: StateRoot,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GuestFaultContext {
    pub record: GuestFaultRecordV1,
    pub service_id: Option<u32>,
    pub code_hash: StateRoot,
}

impl GuestFaultContext {
    fn json(&self) -> Value {
        let code = GuestFaultCodeV1::from_u32(self.record.code)
            .map(GuestFaultCodeV1::as_str)
            .unwrap_or("GUEST_FAULT_UNKNOWN");
        let stage = GuestFaultStageV1::from_u32(self.record.stage)
            .map(GuestFaultStageV1::as_str)
            .unwrap_or("unknown");
        json!({
            "code": code,
            "message": guest_fault_message(code),
            "stage": stage,
            "serviceId": self.service_id,
            "codeHash": hash_hex(&self.code_hash),
            "details": {
                "requestedBytes": self.record.requested_bytes,
                "alignment": self.record.alignment,
                "heapCommittedBytes": self.record.heap_committed_bytes,
                "heapMaxBytes": self.record.heap_max_bytes,
                "allocatorLiveRequestedBytes": self.record.live_requested_bytes,
                "allocatorHighWaterRequestedBytes": self.record.high_water_requested_bytes,
                "allocatorCumulativeRequestedBytes": self.record.cumulative_requested_bytes,
            }
        })
    }
}

fn pvm_out_of_gas_info(
    service_id: Option<u32>,
    code_hash: StateRoot,
    stage: &'static str,
) -> Value {
    json!({
        "code": "PVM_OUT_OF_GAS",
        "message": "PolkaVM execution exhausted its configured gas budget",
        "stage": stage,
        "serviceId": service_id,
        "codeHash": hash_hex(&code_hash),
        "details": {"gasLimit": PVM_PREFLIGHT_GAS_LIMIT},
    })
}

fn pvm_execution_stage(export: &str) -> &'static str {
    match export {
        "jamscript_plan_v1" => "plan",
        "minijam_refine" => "refine",
        _ => "invocation",
    }
}

fn guest_fault_message(code: &str) -> &'static str {
    match code {
        "GUEST_HEAP_LIMIT_EXCEEDED" => "Guest allocation exceeded the configured heap budget",
        "GUEST_MEMORY_GROW_FAILED" => {
            "Guest memory growth was rejected by the execution environment"
        }
        "GUEST_MEMORY_ALLOCATION_FAILED" => "Guest allocation could not be satisfied",
        "GUEST_PANIC" => "Guest panicked during execution",
        "GUEST_MEMORY_CONFIG_INVALID" => "Guest heap configuration is invalid for this artifact",
        "GUEST_ABORT" => "Guest explicitly aborted execution",
        _ => "Guest reported an unrecognized fault",
    }
}

impl PvmApplication {
    pub fn canonical_code_hash(&self) -> StateRoot {
        self.canonical_code_hash
    }

    pub fn metadata(&self) -> Result<BackendMetadataV1, BackendError> {
        let bytes = self.invoke("jamscript_backend_metadata_v1", &[], [0; 32], None)?;
        BackendMetadataV1::decode(&bytes).map_err(BackendError::Wire)
    }

    pub fn plan_encoded(&self, input: &[u8]) -> Result<Vec<u8>, BackendError> {
        self.plan_encoded_with_network_domain(input, [0; 32])
    }

    pub fn plan_encoded_with_network_domain(
        &self,
        input: &[u8],
        network_domain: StateRoot,
    ) -> Result<Vec<u8>, BackendError> {
        self.invoke("jamscript_plan_v1", input, network_domain, None)
    }

    pub fn plan_with_keys(
        &self,
        actions: &[Vec<u8>],
        keys: &[Vec<u8>],
    ) -> Result<PlannerResult, BackendError> {
        let plan = StateAccessPlanV1::from_keys(keys).map_err(BackendError::Wire)?;
        self.plan_with_witness(
            actions,
            service_runtime_core::ManagedStateWitnessV1 {
                version: service_runtime_core::ManagedStateWitnessV1::VERSION,
                parent_root: EMPTY_STATE_ROOT_V1,
                access_plan: plan,
                storage_proof: Vec::new(),
            },
        )
    }

    pub fn plan_with_witness(
        &self,
        actions: &[Vec<u8>],
        managed_state: service_runtime_core::ManagedStateWitnessV1,
    ) -> Result<PlannerResult, BackendError> {
        self.plan_with_external_witness(actions, managed_state, Vec::new())
    }

    pub fn plan_with_external_witness(
        &self,
        actions: &[Vec<u8>],
        managed_state: service_runtime_core::ManagedStateWitnessV1,
        external_state: Vec<service_runtime_core::ExternalStateWitnessV1>,
    ) -> Result<PlannerResult, BackendError> {
        self.plan_with_external_witness_and_network_domain(
            actions,
            managed_state,
            external_state,
            [0; 32],
        )
    }

    pub fn plan_with_external_witness_and_network_domain(
        &self,
        actions: &[Vec<u8>],
        managed_state: service_runtime_core::ManagedStateWitnessV1,
        external_state: Vec<service_runtime_core::ExternalStateWitnessV1>,
        network_domain: StateRoot,
    ) -> Result<PlannerResult, BackendError> {
        self.plan_with_external_witness_and_network_domain_for_service_id(
            actions,
            managed_state,
            external_state,
            network_domain,
            None,
        )
    }

    fn plan_with_external_witness_and_network_domain_for_service_id(
        &self,
        actions: &[Vec<u8>],
        managed_state: service_runtime_core::ManagedStateWitnessV1,
        external_state: Vec<service_runtime_core::ExternalStateWitnessV1>,
        network_domain: StateRoot,
        service_id: Option<u32>,
    ) -> Result<PlannerResult, BackendError> {
        let input = RuntimeRefineInputV1 {
            version: RuntimeRefineInputV1::VERSION,
            managed_state,
            external_state,
            actions: actions.to_vec(),
        };
        let encoded = input.encode().map_err(BackendError::Wire)?;
        let output = self.invoke("jamscript_plan_v1", &encoded, network_domain, service_id)?;
        if let Ok((service_id, key)) =
            service_runtime_core::decode_planner_need_external_state(&output)
        {
            return Ok(PlannerResult {
                local_access_keys: Vec::new(),
                external_access_keys: BTreeMap::from([(service_id, vec![key])]),
            });
        }
        if let Ok(key) = service_runtime_core::decode_planner_need_state(&output) {
            return Ok(PlannerResult {
                local_access_keys: vec![key],
                external_access_keys: BTreeMap::new(),
            });
        }
        if output == [0] || RuntimeRefineOutputV1::decode(&output).is_ok() {
            return Ok(PlannerResult::default());
        }
        if env_u64("MINIJAM_E2E_DIAGNOSTICS", 0) == 1 {
            let guest_code = <[u8; 4]>::try_from(output.as_slice())
                .ok()
                .map(u32::from_le_bytes);
            eprintln!(
                "PVM_PLAN_REJECTED serviceId={service_id:?} outputBytes={} guestCode={guest_code:?}",
                output.len()
            );
        }
        Err(BackendError::Planner(PlannerError::ApplicationRejected))
    }

    pub fn refine_encoded(&self, input: &[u8]) -> Result<RuntimeRefineOutputV1, BackendError> {
        self.refine_encoded_with_network_domain(input, [0; 32])
    }

    pub fn refine_encoded_with_network_domain(
        &self,
        input: &[u8],
        network_domain: StateRoot,
    ) -> Result<RuntimeRefineOutputV1, BackendError> {
        self.refine_encoded_with_network_domain_for_service_id(input, network_domain, None)
    }

    fn refine_encoded_with_network_domain_for_service_id(
        &self,
        input: &[u8],
        network_domain: StateRoot,
        service_id: Option<u32>,
    ) -> Result<RuntimeRefineOutputV1, BackendError> {
        let bytes = self.invoke("minijam_refine", input, network_domain, service_id)?;
        RuntimeRefineOutputV1::decode(&bytes).map_err(BackendError::Wire)
    }

    fn invoke(
        &self,
        export: &str,
        payload: &[u8],
        network_domain: StateRoot,
        service_id: Option<u32>,
    ) -> Result<Vec<u8>, BackendError> {
        self.invoke_with_gas(
            export,
            payload,
            network_domain,
            service_id,
            PVM_PREFLIGHT_GAS_LIMIT,
        )
    }

    fn invoke_with_gas(
        &self,
        export: &str,
        payload: &[u8],
        network_domain: StateRoot,
        service_id: Option<u32>,
        gas_limit: i64,
    ) -> Result<Vec<u8>, BackendError> {
        self.invoke_with_gas_diagnostics(
            export,
            payload,
            network_domain,
            service_id,
            gas_limit,
            env_u64("MINIJAM_E2E_DIAGNOSTICS", 0) == 1,
        )
    }

    fn invoke_with_gas_diagnostics(
        &self,
        export: &str,
        payload: &[u8],
        network_domain: StateRoot,
        service_id: Option<u32>,
        gas_limit: i64,
        diagnostics_enabled: bool,
    ) -> Result<Vec<u8>, BackendError> {
        let mut config = PvmConfig::new();
        config.set_backend(Some(BackendKind::Interpreter));
        let engine = Engine::new(&config).map_err(|error| BackendError::Pvm(error.to_string()))?;
        let mut module_config = ModuleConfig::new();
        module_config.set_gas_metering(Some(GasMeteringKind::Sync));
        let module = Module::new(&engine, &module_config, self.bytes.as_ref().clone().into())
            .map_err(|error| BackendError::Pvm(error.to_string()))?;
        let payload_for_host = payload.to_vec();
        let mut linker: Linker<(), MemoryAccessError> = Linker::new();
        linker
            .define_untyped("minijam_fetch", move |caller| {
                let output = caller.instance.reg(Reg::A0) as u32;
                let offset = caller.instance.reg(Reg::A1) as usize;
                let capacity = caller.instance.reg(Reg::A2) as usize;
                let mode = caller.instance.reg(Reg::A3);
                let index = caller.instance.reg(Reg::A4);
                let value = if mode == 13 && index == 0 {
                    payload_for_host.as_slice()
                } else {
                    &[]
                };
                if (value.is_empty() && !(mode == 13 && index == 0)) || offset > value.len() {
                    caller.instance.set_reg(Reg::A0, u64::MAX);
                } else {
                    let remaining = &value[offset..];
                    if remaining.len() <= capacity {
                        caller.instance.write_memory(output, remaining)?;
                    }
                    caller.instance.set_reg(Reg::A0, remaining.len() as u64);
                }
                Ok(())
            })
            .map_err(|error| BackendError::Pvm(error.to_string()))?;
        let network_domain_for_host = network_domain;
        linker
            .define_untyped("minijam_network_domain", move |caller| {
                let output = caller.instance.reg(Reg::A0) as u32;
                let capacity = caller.instance.reg(Reg::A1) as usize;
                let output_size = caller.instance.reg(Reg::A2) as u32;
                if capacity < network_domain_for_host.len() {
                    caller.instance.set_reg(Reg::A0, u64::MAX);
                    return Ok(());
                }
                caller
                    .instance
                    .write_memory(output, &network_domain_for_host)?;
                caller.instance.write_memory(
                    output_size,
                    &(network_domain_for_host.len() as u64).to_le_bytes(),
                )?;
                caller.instance.set_reg(Reg::A0, 0);
                Ok(())
            })
            .map_err(|error| BackendError::Pvm(error.to_string()))?;
        linker.define_fallback(|caller, _| {
            caller.instance.set_reg(Reg::A0, u64::MAX);
            Ok(())
        });
        let pre = linker
            .instantiate_pre(&module)
            .map_err(|error| BackendError::Pvm(error.to_string()))?;
        let mut instance = pre
            .instantiate()
            .map_err(|error| BackendError::Pvm(error.to_string()))?;
        instance.set_gas(gas_limit);
        if let Err(error) = instance.call_typed_and_get_result::<u64, _>(&mut (), export, ()) {
            let program_counter = instance.program_counter();
            let failure_kind = match &error {
                PvmCallError::Trap => "TRAP",
                PvmCallError::NotEnoughGas => "OUT_OF_GAS",
                PvmCallError::Error(error) if error.to_string().contains("export not found") => {
                    "INVALID_EXPORT"
                }
                PvmCallError::Error(_) | PvmCallError::User(_) => "HOST_OR_RUNTIME_ERROR",
                PvmCallError::Step => "STEP",
            };
            let (action_selector, ownership_kind) = pvm_action_diagnostic_context(payload);
            // This log intentionally includes only public routing metadata and
            // runtime location. It never includes the action payload, signature,
            // ownership proof, or wallet credentials.
            eprintln!(
                "PVM_INVOKE_FAILED serviceId={} codeHash={} artifactDigest={} export={export} selector={action_selector} ownershipKind={ownership_kind} kind={failure_kind} error={error:?} program_counter={program_counter:?} gasLimit={gas_limit} gasRemaining={}",
                service_id.map(|id| id.to_string()).unwrap_or_else(|| "unknown".into()),
                hash_hex(&self.canonical_code_hash),
                hash_hex(&self.artifact_digest),
                instance.gas(),
            );
            if matches!(&error, PvmCallError::NotEnoughGas) {
                return Err(BackendError::PvmOutOfGas {
                    service_id,
                    code_hash: self.canonical_code_hash,
                    stage: pvm_execution_stage(export),
                });
            }
            if matches!(&error, PvmCallError::Trap) {
                if let Some(record) =
                    read_guest_memory_record(&mut instance).filter(|record| record.code != 0)
                {
                    let fault = GuestFaultContext {
                        record,
                        service_id,
                        code_hash: self.canonical_code_hash,
                    };
                    eprintln!(
                        "PVM_GUEST_FAULT serviceId={} codeHash={} artifactDigest={} export={export} errorInfo={}",
                        service_id.map(|id| id.to_string()).unwrap_or_else(|| "unknown".into()),
                        hash_hex(&self.canonical_code_hash),
                        hash_hex(&self.artifact_digest),
                        serde_json::to_string(&fault.json()).unwrap_or_else(|_| "{}".into()),
                    );
                    return Err(BackendError::GuestFault(fault));
                }
            }
            return Err(BackendError::Pvm(format!(
                "{export}: {error:?} program_counter={program_counter:?}"
            )));
        }
        // The successful export's result is returned in A0/A1. Diagnostic
        // exports use the same VM instance and may overwrite those registers,
        // so copy and validate the application result before invoking one.
        let pointer = instance.reg(Reg::A0) as u32;
        let size = instance.reg(Reg::A1) as u32;
        if size as usize > MAX_RECOVERY_BYTES + MAX_PVM_ARTIFACT_BYTES.min(2 * 1024 * 1024) {
            return Err(BackendError::EntryTooLarge);
        }
        let output = instance
            .read_memory(pointer, size)
            .map_err(|error| BackendError::Pvm(error.to_string()))?;

        if diagnostics_enabled {
            if let Some(record) = read_guest_memory_record(&mut instance) {
                eprintln!(
                    "PVM_GUEST_MEMORY serviceId={} codeHash={} artifactDigest={} export={export} stage={} heapCommittedBytes={} heapMaxBytes={} allocatorLiveRequestedBytes={} allocatorHighWaterRequestedBytes={} allocatorCumulativeRequestedBytes={}",
                    service_id.map(|id| id.to_string()).unwrap_or_else(|| "unknown".into()),
                    hash_hex(&self.canonical_code_hash),
                    hash_hex(&self.artifact_digest),
                    GuestFaultStageV1::from_u32(record.stage)
                        .map(GuestFaultStageV1::as_str)
                        .unwrap_or("unknown"),
                    record.heap_committed_bytes,
                    record.heap_max_bytes,
                    record.live_requested_bytes,
                    record.high_water_requested_bytes,
                    record.cumulative_requested_bytes,
                );
            }
        }
        Ok(output)
    }
}

fn read_guest_memory_record(
    instance: &mut polkavm::Instance<(), MemoryAccessError>,
) -> Option<GuestFaultRecordV1> {
    let address = instance
        .call_typed_and_get_result::<u64, _>(&mut (), "jamscript_guest_fault_record_v1", ())
        .ok()? as u32;
    if address == 0 {
        return None;
    }
    let bytes = instance
        .read_memory(address, GUEST_FAULT_RECORD_V1_LEN as u32)
        .ok()?;
    GuestFaultRecordV1::decode(&bytes).ok()
}

fn pvm_action_diagnostic_context(payload: &[u8]) -> (String, String) {
    let Ok(input) = RuntimeRefineInputV1::decode(payload) else {
        return ("unknown".into(), "unknown".into());
    };
    let Some(action) = input.actions.first() else {
        return ("unknown".into(), "unknown".into());
    };
    if let Ok(signed) = jamscript_runtime_core::decode_signed_action_v2(action) {
        return (
            hash_hex(&signed.action_selector),
            format!("{:?}", signed.controller.kind),
        );
    }
    if let Ok(signed) = jamscript_runtime_core::decode_signed_action_v1(action) {
        return (hash_hex(&signed.action_selector), "ED25519".into());
    }
    ("unknown".into(), "unknown".into())
}

impl ApplicationPlanner for PvmApplication {
    fn artifact_digest(&self) -> StateRoot {
        self.artifact_digest
    }

    fn plan(&self, request: &PlannerRequest) -> Result<PlannerResult, PlannerError> {
        self.plan_with_keys(&request.actions, &[])
            .map_err(|_| PlannerError::ApplicationRejected)
    }
}

fn canonical_pvm_code_hash(bytes: &[u8]) -> Result<StateRoot, BackendError> {
    let parts = polkavm_linker::ProgramParts::from_bytes(bytes.to_vec().into())
        .map_err(|error| BackendError::Pvm(error.to_string()))?;
    let blob = ProgramBlob::from_pvm(&parts, std::borrow::Cow::Borrowed(&[]))
        .to_vec()
        .map_err(|error| BackendError::Pvm(error.to_string()))?;
    Ok(service_runtime_core::blake2_256(&blob))
}

pub struct RegisteredApplication<'a> {
    application: &'a dyn ApplicationPlanner,
}

impl<'a> RegisteredApplication<'a> {
    pub fn new(application: &'a dyn ApplicationPlanner) -> Self {
        Self { application }
    }
}

impl ServiceApplication for RegisteredApplication<'_> {
    type Error = StateAccessError;

    fn execute(&self, context: &mut ExecutionContext<'_>, input: &[u8]) -> Result<(), Self::Error> {
        self.application.execute(context, input)
    }
}

#[derive(Clone, Default)]
pub struct ApplicationRegistry {
    by_service_id: BTreeMap<u32, Arc<dyn ApplicationPlanner>>,
}

impl ApplicationRegistry {
    pub fn bind(
        &mut self,
        service: &ServiceRecord,
        planner: Arc<dyn ApplicationPlanner>,
    ) -> Result<(), BackendError> {
        if planner.artifact_digest() != service.application_artifact.digest {
            return Err(BackendError::PlannerArtifactMismatch);
        }
        self.by_service_id.insert(service.service_id, planner);
        Ok(())
    }

    pub fn get(&self, service_id: u32) -> Result<&Arc<dyn ApplicationPlanner>, BackendError> {
        self.by_service_id
            .get(&service_id)
            .ok_or(BackendError::PlannerUnavailable)
    }

    pub fn remove(&mut self, service_id: u32) {
        self.by_service_id.remove(&service_id);
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecoveryEnvelopeV1 {
    pub service_id: u32,
    pub service_key: ServiceKeyV1,
    pub output: RuntimeRefineOutputV1,
}

impl RecoveryEnvelopeV1 {
    pub const VERSION: u8 = RECOVERY_FORMAT_VERSION;

    pub fn encode(&self) -> Result<Vec<u8>, BackendError> {
        let output = self.output.encode().map_err(BackendError::Wire)?;
        let length = u32::try_from(output.len()).map_err(|_| BackendError::EntryTooLarge)?;
        let mut encoded = Vec::with_capacity(1 + 4 + 32 + 4 + output.len());
        encoded.push(Self::VERSION);
        encoded.extend_from_slice(&self.service_id.to_le_bytes());
        encoded.extend_from_slice(self.service_key.as_bytes());
        encoded.extend_from_slice(&length.to_le_bytes());
        encoded.extend_from_slice(&output);
        Ok(encoded)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, BackendError> {
        if bytes.len() > MAX_RECOVERY_BYTES + 128 * 1024 {
            return Err(BackendError::EntryTooLarge);
        }
        let mut reader = EnvelopeReader { bytes, offset: 0 };
        if reader.u8()? != Self::VERSION {
            return Err(BackendError::InvalidEnvelope);
        }
        let service_id = reader.u32()?;
        let service_key = ServiceKeyV1::new(reader.array::<32>()?);
        let output = RuntimeRefineOutputV1::decode(&reader.bytes(MAX_RECOVERY_BYTES + 128 * 1024)?)
            .map_err(BackendError::Wire)?;
        if reader.remaining() != 0 {
            return Err(BackendError::InvalidEnvelope);
        }
        Ok(Self {
            service_id,
            service_key,
            output,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BackendError {
    Registry(RegistryError),
    Provider(ProviderError),
    Wire(WireError),
    InvalidEnvelope,
    EntryTooLarge,
    TruncatedLog,
    UnknownService,
    ServiceKeyMismatch,
    RecoveryNotCanonical,
    PlannerArtifactMismatch,
    PlannerUnavailable,
    Planner(PlannerError),
    NotSubmitted(String),
    ArtifactNotFound,
    ArtifactTooLarge,
    ArtifactDigestMismatch,
    ArtifactCorrupt,
    ArtifactStore(String),
    Database(String),
    DatabaseInUse(String),
    SchemaMismatch,
    GenesisMismatch,
    ServiceStateCorrupt(u32),
    StateNotMaterialized,
    ServiceCorrupt(u32),
    Pvm(String),
    PvmOutOfGas {
        service_id: Option<u32>,
        code_hash: StateRoot,
        stage: &'static str,
    },
    NotSubmittedPvmOutOfGas {
        service_id: Option<u32>,
        code_hash: StateRoot,
        stage: &'static str,
    },
    GuestFault(GuestFaultContext),
    NotSubmittedGuestFault(GuestFaultContext),
    CodeHashMismatch,
    WrongNetwork,
    InvalidMetadata,
    StaleContext,
    BestContextUnavailable,
    QueueFull {
        retry_after_ms: u64,
    },
    PredictionStale,
    WorkNotFound,
    Rpc(String),
}

impl fmt::Display for BackendError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl std::error::Error for BackendError {}

impl From<RegistryError> for BackendError {
    fn from(error: RegistryError) -> Self {
        Self::Registry(error)
    }
}

impl From<ProviderError> for BackendError {
    fn from(error: ProviderError) -> Self {
        Self::Provider(error)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct CapabilitiesV1 {
    pub protocol_version: u32,
    pub managed_state_version: u32,
    pub multi_service: bool,
    pub external_state_witness: bool,
    pub dynamic_pvm_services: bool,
}

impl Default for CapabilitiesV1 {
    fn default() -> Self {
        Self {
            protocol_version: BACKEND_PROTOCOL_VERSION_V1,
            managed_state_version: 1,
            multi_service: true,
            external_state_witness: true,
            dynamic_pvm_services: false,
        }
    }
}

/// A chain-facing registration validator. The public backend must not accept
/// an arbitrary `(service_id, code_hash)` claim without checking it against
/// canonical Service metadata first.
pub trait ServiceRegistrationValidator: Send + Sync {
    fn validate(&self, record: &ServiceRecord) -> Result<(), BackendError>;
}

/// The network-specific portion of the backend. The shared daemon owns
/// Service routing, proof-backed state, and recovery; this narrow trait keeps
/// node/Formal RPC details below the application-facing endpoint.
pub trait BackendWorkGateway: Send + Sync {
    fn submit_work(&self, params: Value) -> Result<Value, BackendError>;
    fn work_status(&self, params: Value) -> Result<Value, BackendError>;
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FinalizedContextV1 {
    pub block_hash: StateRoot,
    pub block_number: u32,
    pub state_root: StateRoot,
    pub slot: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChainServiceInfoV1 {
    pub service_id: u32,
    pub code_hash: StateRoot,
}

/// Network boundary used by the production engine. The backend never reads
/// node or Formal RPCs from request handlers directly; this interface keeps
/// finality, preimages, storage, and work submission in one auditable layer.
pub trait BackendNetwork: Send + Sync {
    fn genesis_hash(&self) -> Result<StateRoot, BackendError>;
    fn network_domain(&self) -> Result<StateRoot, BackendError> {
        self.genesis_hash()
    }
    fn finalized_context(&self) -> Result<FinalizedContextV1, BackendError>;
    fn best_context(&self) -> Result<FinalizedContextV1, BackendError> {
        Err(BackendError::BestContextUnavailable)
    }
    fn context_at(&self, block_hash: StateRoot) -> Result<FinalizedContextV1, BackendError> {
        let finalized = self.finalized_context()?;
        if finalized.block_hash == block_hash {
            return Ok(finalized);
        }
        let best = self.best_context()?;
        if best.block_hash == block_hash {
            return Ok(best);
        }
        Err(BackendError::Rpc("STALE_CONTEXT".into()))
    }
    fn service_info(
        &self,
        context: &FinalizedContextV1,
        service_id: u32,
    ) -> Result<Option<ChainServiceInfoV1>, BackendError>;
    fn service_storage_at(
        &self,
        context: &FinalizedContextV1,
        service_id: u32,
        key: &[u8],
    ) -> Result<Option<Vec<u8>>, BackendError>;
    fn service_code(
        &self,
        context: &FinalizedContextV1,
        service_id: u32,
        code_hash: StateRoot,
    ) -> Result<Option<Vec<u8>>, BackendError>;
    fn submit_work(&self, params: Value) -> Result<Value, BackendError>;
    fn work_status(&self, params: Value) -> Result<Value, BackendError>;
}

pub struct MiniJamNetworkGateway<T> {
    pub transport: T,
    pub node_rpc: String,
    pub formal_rpc: String,
    pub timeout: Duration,
}

const DEFAULT_BATCH_MAX_ACTIONS: usize = 4;
const DEFAULT_BATCH_FLUSH_MS: u64 = 50;
const DEFAULT_MAX_QUEUED_PER_SERVICE: usize = 1024;
const DEFAULT_MAX_QUEUED_PER_SENDER: usize = 64;
const FUTURE_NONCE_RECHECK_DELAY: Duration = Duration::from_secs(1);
const COORDINATOR_RECONCILE_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Clone)]
struct PendingAction {
    logical_id: String,
    action: Vec<u8>,
    sender: Option<[u8; 32]>,
    nonce: Option<u64>,
    nonce_storage_key: Option<Vec<u8>>,
    valid_until: Option<u64>,
    arrival_sequence: u64,
    enqueued_at: Instant,
    params: Value,
    extrinsics: Vec<String>,
}

#[derive(Clone)]
struct LogicalTransaction {
    service_id: u32,
    batch_id: Option<String>,
    package_hash: Option<StateRoot>,
    action_index: Option<usize>,
    error: Option<String>,
    error_info: Option<Value>,
    submission_unknown: bool,
    best_included: bool,
}

#[derive(Clone)]
struct InFlightBatch {
    service_id: u32,
    logical_transaction_ids: Vec<String>,
    package_hash: Option<StateRoot>,
    predicted_output: Option<RuntimeRefineOutputV1>,
    materialized: bool,
    diagnostics_emitted: bool,
    created_at: Instant,
    last_status: Option<String>,
}

#[derive(Clone)]
struct InFlightBatchSnapshot {
    batch_id: String,
    service_id: u32,
    package_hash: Option<StateRoot>,
    logical_transaction_ids: Vec<String>,
    materialized: bool,
    age: Duration,
}

#[derive(Clone)]
struct QueuedTransactionSnapshot {
    transaction_id: String,
    service_id: u32,
    sender: Option<[u8; 32]>,
    nonce: Option<u64>,
    valid_until: Option<u64>,
    arrival_sequence: u64,
    age: Duration,
}

#[derive(Default)]
struct BatchSelection {
    selected: Vec<usize>,
    stale: Vec<usize>,
}

#[derive(Default)]
struct TransactionCoordinatorState {
    next_sequences: BTreeMap<u32, u64>,
    next_arrival_sequence: u64,
    next_batch_id: u64,
    queued: BTreeMap<u32, Vec<PendingAction>>,
    flush_deadlines: BTreeMap<u32, Instant>,
    flushing: BTreeSet<u32>,
    in_flight: BTreeMap<u32, String>,
    transactions: BTreeMap<String, LogicalTransaction>,
    batches: BTreeMap<String, InFlightBatch>,
}

struct BatchToSubmit {
    batch_id: String,
    actions: Vec<Vec<u8>>,
    params: Value,
    extrinsics: Vec<String>,
}

struct TransactionCoordinator {
    state: Mutex<TransactionCoordinatorState>,
    wake: Condvar,
    max_actions: usize,
    flush_delay: Duration,
    max_queued_per_service: usize,
    max_queued_per_sender: usize,
}

fn select_canonical_indices(
    pending: &[PendingAction],
    expected_nonces: &BTreeMap<[u8; 32], u64>,
    max_actions: usize,
) -> BatchSelection {
    let mut selection = BatchSelection::default();
    let mut remaining = (0..pending.len()).collect::<BTreeSet<_>>();
    let mut tentative = expected_nonces.clone();
    let mut admission_order = (0..pending.len()).collect::<Vec<_>>();
    admission_order.sort_by_key(|index| (pending[*index].arrival_sequence, *index));
    loop {
        let mut progress = false;
        for index in &admission_order {
            let index = *index;
            if !remaining.contains(&index) {
                continue;
            }
            let item = &pending[index];
            let eligible = match (item.sender, item.nonce) {
                (Some(sender), Some(nonce)) => {
                    let expected = tentative.get(&sender).copied().unwrap_or_default();
                    match nonce.cmp(&expected) {
                        std::cmp::Ordering::Less => {
                            remaining.remove(&index);
                            selection.stale.push(index);
                            progress = true;
                            continue;
                        }
                        std::cmp::Ordering::Equal => {
                            tentative.insert(sender, expected.saturating_add(1));
                            true
                        }
                        std::cmp::Ordering::Greater => false,
                    }
                }
                (None, None) => true,
                _ => false,
            };
            if eligible {
                remaining.remove(&index);
                selection.selected.push(index);
                progress = true;
                if selection.selected.len() == max_actions {
                    return selection;
                }
            }
        }
        if !progress {
            return selection;
        }
    }
}

impl TransactionCoordinator {
    fn new() -> Self {
        Self {
            state: Mutex::new(TransactionCoordinatorState::default()),
            wake: Condvar::new(),
            max_actions: env_usize("JAMSCRIPT_BATCH_MAX_ACTIONS", DEFAULT_BATCH_MAX_ACTIONS).max(1),
            flush_delay: Duration::from_millis(env_u64(
                "JAMSCRIPT_BATCH_FLUSH_MS",
                DEFAULT_BATCH_FLUSH_MS,
            )),
            max_queued_per_service: env_usize(
                "JAMSCRIPT_MAX_QUEUED_PER_SERVICE",
                DEFAULT_MAX_QUEUED_PER_SERVICE,
            )
            .max(1),
            max_queued_per_sender: env_usize(
                "JAMSCRIPT_MAX_QUEUED_PER_SENDER",
                DEFAULT_MAX_QUEUED_PER_SENDER,
            )
            .max(1),
        }
    }

    fn enqueue(
        &self,
        service_id: u32,
        action: Vec<u8>,
        params: Value,
    ) -> Result<String, BackendError> {
        let (sender, nonce, nonce_storage_key, valid_until) =
            if let Ok(signed) = jamscript_runtime_core::decode_signed_action_v1(&action) {
                if signed.public_key.len() == 32 {
                    let mut sender = [0u8; 32];
                    sender.copy_from_slice(signed.public_key);
                    (
                        Some(sender),
                        Some(signed.nonce),
                        Some(jamscript_runtime_core::nonce_key(&sender)),
                        Some(signed.valid_until),
                    )
                } else {
                    (None, None, None, Some(signed.valid_until))
                }
            } else if let Ok(signed) = jamscript_runtime_core::decode_signed_action_v2(&action) {
                let owner = signed.act_as.as_ref().unwrap_or(&signed.controller);
                let sender = owner.key().ok();
                let nonce_key = jamscript_runtime_core::ownership_nonce_key(owner).ok();
                (
                    sender,
                    Some(signed.nonce),
                    nonce_key,
                    Some(signed.valid_until),
                )
            } else {
                (None, None, None, None)
            };
        let mut state = self
            .state
            .lock()
            .map_err(|_| BackendError::Rpc("transaction coordinator lock poisoned".into()))?;
        let queue = state.queued.get(&service_id).map_or(0, Vec::len);
        let queued_for_sender = sender.map_or(0, |sender| {
            state
                .queued
                .get(&service_id)
                .into_iter()
                .flatten()
                .filter(|item| item.sender == Some(sender))
                .count()
        });
        if queue >= self.max_queued_per_service || queued_for_sender >= self.max_queued_per_sender {
            return Err(BackendError::QueueFull {
                retry_after_ms: self
                    .flush_delay
                    .as_millis()
                    .max(100)
                    .min(u128::from(u64::MAX)) as u64,
            });
        }
        let sequence = state.next_sequences.entry(service_id).or_default();
        let current = *sequence;
        *sequence = sequence.saturating_add(1);
        let mut id_input = Vec::with_capacity(4 + 8 + action.len());
        id_input.extend_from_slice(&service_id.to_le_bytes());
        id_input.extend_from_slice(&current.to_le_bytes());
        id_input.extend_from_slice(&action);
        let logical_id = hash_hex(&service_runtime_core::blake2_256(&id_input));
        let action_selector = jamscript_runtime_core::decode_signed_action_v1(&action)
            .map(|signed| signed.action_selector)
            .or_else(|_| {
                jamscript_runtime_core::decode_signed_action_v2(&action)
                    .map(|signed| signed.action_selector)
            })
            .map(|selector| hash_hex(&selector))
            .unwrap_or_else(|_| "unknown".into());
        let arrival_sequence = state.next_arrival_sequence;
        state.next_arrival_sequence = state.next_arrival_sequence.saturating_add(1);
        let extrinsics = params
            .get("extrinsicsBase64")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        state.transactions.insert(
            logical_id.clone(),
            LogicalTransaction {
                service_id,
                batch_id: None,
                package_hash: None,
                action_index: None,
                error: None,
                error_info: None,
                submission_unknown: false,
                best_included: false,
            },
        );
        state
            .queued
            .entry(service_id)
            .or_default()
            .push(PendingAction {
                logical_id: logical_id.clone(),
                action,
                sender,
                nonce,
                nonce_storage_key,
                valid_until,
                arrival_sequence,
                enqueued_at: Instant::now(),
                params,
                extrinsics,
            });
        state
            .flush_deadlines
            .entry(service_id)
            .or_insert_with(|| Instant::now() + self.flush_delay);
        self.wake.notify_all();
        drop(state);
        eprintln!("TX_ENQUEUED service_id={service_id} transaction_id={logical_id} action_selector={action_selector} arrival_sequence={arrival_sequence}");
        Ok(logical_id)
    }

    fn is_batch_ready(&self, service_id: u32) -> Result<bool, BackendError> {
        let state = self
            .state
            .lock()
            .map_err(|_| BackendError::Rpc("transaction coordinator lock poisoned".into()))?;
        if state.in_flight.contains_key(&service_id) || state.flushing.contains(&service_id) {
            return Ok(false);
        }
        let queue = state.queued.get(&service_id).map_or(0, Vec::len);
        let deadline_reached = state
            .flush_deadlines
            .get(&service_id)
            .is_some_and(|deadline| Instant::now() >= *deadline);
        Ok(queue != 0 && (queue >= self.max_actions || deadline_reached))
    }

    fn pending_senders(&self, service_id: u32) -> Vec<([u8; 32], Vec<u8>)> {
        self.state
            .lock()
            .ok()
            .and_then(|state| state.queued.get(&service_id).cloned())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|item| item.sender.zip(item.nonce_storage_key))
            .collect()
    }

    fn in_flight_batches(&self) -> Vec<InFlightBatchSnapshot> {
        self.state
            .lock()
            .ok()
            .map(|state| {
                state
                    .in_flight
                    .iter()
                    .filter_map(|(service_id, batch_id)| {
                        let batch = state.batches.get(batch_id)?;
                        Some(InFlightBatchSnapshot {
                            batch_id: batch_id.clone(),
                            service_id: *service_id,
                            package_hash: batch.package_hash,
                            logical_transaction_ids: batch.logical_transaction_ids.clone(),
                            materialized: batch.materialized,
                            age: batch.created_at.elapsed(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn queued_transactions(&self, service_id: Option<u32>) -> Vec<QueuedTransactionSnapshot> {
        self.state
            .lock()
            .ok()
            .map(|state| {
                state
                    .queued
                    .iter()
                    .filter(|(queued_service_id, _)| {
                        service_id.is_none_or(|filter| filter == **queued_service_id)
                    })
                    .flat_map(|(queued_service_id, queue)| {
                        queue.iter().map(|item| QueuedTransactionSnapshot {
                            transaction_id: item.logical_id.clone(),
                            service_id: *queued_service_id,
                            sender: item.sender,
                            nonce: item.nonce,
                            valid_until: item.valid_until,
                            arrival_sequence: item.arrival_sequence,
                            age: item.enqueued_at.elapsed(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn is_flushing(&self, service_id: u32) -> bool {
        self.state
            .lock()
            .ok()
            .is_some_and(|state| state.flushing.contains(&service_id))
    }

    fn record_batch_status(&self, batch_id: &str, status: &str) -> bool {
        self.state
            .lock()
            .ok()
            .and_then(|mut state| {
                let batch = state.batches.get_mut(batch_id)?;
                if batch.last_status.as_deref() == Some(status) {
                    return Some(false);
                }
                batch.last_status = Some(status.to_owned());
                Some(true)
            })
            .unwrap_or(false)
    }

    fn queued_services(&self) -> Vec<u32> {
        self.state
            .lock()
            .ok()
            .map(|state| state.queued.keys().copied().collect())
            .unwrap_or_default()
    }

    fn take_ready_batch(
        &self,
        service_id: u32,
        expected_nonces: &BTreeMap<[u8; 32], u64>,
        finalized_slot: u64,
    ) -> Result<Option<BatchToSubmit>, BackendError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| BackendError::Rpc("transaction coordinator lock poisoned".into()))?;
        if state.in_flight.contains_key(&service_id) || state.flushing.contains(&service_id) {
            return Ok(None);
        }
        let queue = state.queued.get(&service_id).map_or(0, Vec::len);
        let deadline_reached = state
            .flush_deadlines
            .get(&service_id)
            .is_some_and(|deadline| Instant::now() >= *deadline);
        if queue == 0 || (queue < self.max_actions && !deadline_reached) {
            return Ok(None);
        }
        let pending = state.queued.remove(&service_id).unwrap_or_default();
        if pending.iter().any(|item| {
            item.sender
                .is_some_and(|sender| !expected_nonces.contains_key(&sender))
        }) {
            state.queued.insert(service_id, pending);
            state
                .flush_deadlines
                .insert(service_id, Instant::now() + FUTURE_NONCE_RECHECK_DELAY);
            return Ok(None);
        }

        let mut viable = Vec::with_capacity(pending.len());
        for item in pending {
            if item
                .valid_until
                .is_some_and(|valid_until| finalized_slot > valid_until)
            {
                if let Some(transaction) = state.transactions.get_mut(&item.logical_id) {
                    transaction.error = Some(
                        "EXPIRED_BEFORE_DISPATCH: signed action validity slot has expired".into(),
                    );
                }
                eprintln!("TX_EXPIRED service_id={service_id} transaction_id={} valid_until={} finalized_slot={finalized_slot}", item.logical_id, item.valid_until.unwrap_or_default());
            } else {
                viable.push(item);
            }
        }

        let selection = select_canonical_indices(&viable, expected_nonces, self.max_actions);
        for index in &selection.stale {
            let item = &viable[*index];
            if let Some(transaction) = state.transactions.get_mut(&item.logical_id) {
                transaction.error = Some(
                    "STALE_NONCE: signed action nonce is lower than the canonical expected nonce"
                        .into(),
                );
            }
            eprintln!(
                "TX_STALE_NONCE service_id={service_id} transaction_id={} nonce={}",
                item.logical_id,
                item.nonce.unwrap_or_default()
            );
        }

        let selected = selection
            .selected
            .iter()
            .map(|index| viable[*index].clone())
            .collect::<Vec<_>>();
        let removed = selection
            .selected
            .iter()
            .chain(selection.stale.iter())
            .copied()
            .collect::<BTreeSet<_>>();
        let remaining = viable
            .into_iter()
            .enumerate()
            .filter_map(|(index, item)| (!removed.contains(&index)).then_some(item))
            .collect::<Vec<_>>();
        if remaining.is_empty() {
            state.queued.remove(&service_id);
            state.flush_deadlines.remove(&service_id);
        } else {
            state.queued.insert(service_id, remaining);
            let delay = if selected.is_empty() {
                FUTURE_NONCE_RECHECK_DELAY
            } else {
                self.flush_delay
            };
            state
                .flush_deadlines
                .insert(service_id, Instant::now() + delay);
        }
        if selected.is_empty() {
            return Ok(None);
        }
        let batch_id = format!("batch-{}", state.next_batch_id);
        state.next_batch_id = state.next_batch_id.saturating_add(1);
        let logical_transaction_ids = selected
            .iter()
            .map(|item| item.logical_id.clone())
            .collect::<Vec<_>>();
        let mut params = selected
            .first()
            .map(|item| item.params.clone())
            .ok_or_else(|| BackendError::Rpc("empty transaction batch".into()))?;
        let extrinsics = selected
            .iter()
            .flat_map(|item| item.extrinsics.iter().cloned())
            .collect::<Vec<_>>();
        params["extrinsicsBase64"] =
            Value::Array(extrinsics.iter().cloned().map(Value::String).collect());
        for (index, item) in selected.iter().enumerate() {
            if let Some(transaction) = state.transactions.get_mut(&item.logical_id) {
                transaction.batch_id = Some(batch_id.clone());
                transaction.action_index = Some(index);
            }
        }
        state.flushing.insert(service_id);
        state.in_flight.insert(service_id, batch_id.clone());
        state.batches.insert(
            batch_id.clone(),
            InFlightBatch {
                service_id,
                logical_transaction_ids: logical_transaction_ids.clone(),
                package_hash: None,
                predicted_output: None,
                materialized: false,
                diagnostics_emitted: false,
                created_at: Instant::now(),
                last_status: None,
            },
        );
        Ok(Some(BatchToSubmit {
            batch_id,
            actions: selected.into_iter().map(|item| item.action).collect(),
            params,
            extrinsics,
        }))
    }

    fn transaction(&self, logical_id: &str) -> Option<LogicalTransaction> {
        self.state
            .lock()
            .ok()
            .and_then(|state| state.transactions.get(logical_id).cloned())
    }

    fn mark_best_included(&self, logical_id: &str) {
        if let Ok(mut state) = self.state.lock() {
            if let Some(transaction) = state.transactions.get_mut(logical_id) {
                transaction.best_included = true;
            }
        }
    }

    fn finish_batch(
        &self,
        batch_id: &str,
        package_hash: StateRoot,
        prediction: RuntimeRefineOutputV1,
    ) {
        if let Ok(mut state) = self.state.lock() {
            let (service_id, transaction_ids) = state
                .batches
                .get_mut(batch_id)
                .map(|batch| {
                    batch.predicted_output = Some(prediction);
                    batch.package_hash = Some(package_hash);
                    (batch.service_id, batch.logical_transaction_ids.clone())
                })
                .unwrap_or_default();
            for transaction_id in transaction_ids {
                if let Some(transaction) = state.transactions.get_mut(&transaction_id) {
                    transaction.package_hash = Some(package_hash);
                }
            }
            state.flushing.remove(&service_id);
            self.wake.notify_all();
        }
    }

    fn fail_batch(&self, batch_id: &str, error: String) {
        self.fail_batch_with_info(batch_id, error, None);
    }

    fn fail_batch_with_info(&self, batch_id: &str, error: String, error_info: Option<Value>) {
        if let Ok(mut state) = self.state.lock() {
            let Some(batch) = state.batches.get(batch_id) else {
                return;
            };
            if batch.materialized {
                return;
            }
            let service_id = batch.service_id;
            let transaction_ids = batch.logical_transaction_ids.clone();
            for transaction_id in transaction_ids {
                if let Some(transaction) = state.transactions.get_mut(&transaction_id) {
                    if transaction.error.is_none() {
                        transaction.error = Some(error.clone());
                        transaction.error_info = error_info.clone();
                    }
                }
            }
            if state
                .in_flight
                .get(&service_id)
                .is_some_and(|current| current == batch_id)
            {
                state.in_flight.remove(&service_id);
            }
            state.flushing.remove(&service_id);
            self.wake.notify_all();
        }
    }

    fn mark_batch_submission_unknown(&self, batch_id: &str, error: String) {
        if let Ok(mut state) = self.state.lock() {
            let Some(batch) = state.batches.get(batch_id) else {
                return;
            };
            let transaction_ids = batch.logical_transaction_ids.clone();
            for transaction_id in transaction_ids {
                if let Some(transaction) = state.transactions.get_mut(&transaction_id) {
                    transaction.submission_unknown = true;
                    transaction.error = Some(error.clone());
                }
            }
            // Keep the service's in-flight lane occupied. The upstream call may
            // have been accepted even though its response was lost, so
            // dispatching a replacement action could duplicate a payment or
            // advance a nonce past an unresolved transaction.
            self.wake.notify_all();
        }
    }

    fn mark_materialized(&self, batch_id: &str) {
        if let Ok(mut state) = self.state.lock() {
            let Some(batch) = state.batches.get_mut(batch_id) else {
                return;
            };
            if batch.materialized {
                return;
            }
            batch.materialized = true;
            let service_id = batch.service_id;
            if state
                .in_flight
                .get(&service_id)
                .is_some_and(|current| current == batch_id)
            {
                state.in_flight.remove(&service_id);
            }
            state.flushing.remove(&service_id);
            self.wake.notify_all();
        }
    }

    fn emit_diagnostics(&self, batch_id: &str, package_hash: StateRoot) {
        if env_u64("MINIJAM_E2E_DIAGNOSTICS", 0) != 1 {
            return;
        }
        if let Ok(mut state) = self.state.lock() {
            if let Some(batch) = state.batches.get_mut(batch_id) {
                if batch.diagnostics_emitted {
                    return;
                }
                if let Some(prediction) = batch.predicted_output.as_ref() {
                    let predicted_hash = prediction
                        .encode()
                        .map(|encoded| hash_hex(&service_runtime_core::blake2_256(&encoded)))
                        .unwrap_or_else(|_| "encode-error".into());
                    eprintln!(
                        "BATCH_ID={} PACKAGE_HASH={} BATCH_PARENT_ROOT={} BATCH_NEW_ROOT={} PREDICTED_OUTPUT_BLAKE2={}",
                        batch_id,
                        hash_hex(&package_hash),
                        hash_hex(&prediction.parent_root),
                        hash_hex(&prediction.new_root),
                        predicted_hash,
                    );
                    batch.diagnostics_emitted = true;
                }
            }
        }
    }
}

/// Consensus-facing orchestration. It discovers the immutable read set with
/// the PVM planner, builds proof witnesses from the service-scoped provider,
/// preflights the exact refine bytes, and only then sends them to Formal.
pub struct BackendEngine {
    network: Arc<dyn BackendNetwork>,
    loader: Arc<PvmArtifactLoader>,
}

impl BackendEngine {
    pub fn new(network: Arc<dyn BackendNetwork>, loader: Arc<PvmArtifactLoader>) -> Self {
        Self { network, loader }
    }

    pub fn submit(&self, state: &mut BackendState, params: Value) -> Result<Value, BackendError> {
        let action = BASE64
            .decode(required_str(&params, "payloadBase64")?)
            .map_err(|error| BackendError::Rpc(format!("invalid payloadBase64: {error}")))?;
        self.submit_actions(state, params, vec![action])
            .map(|(result, _)| result)
    }

    pub fn submit_actions(
        &self,
        state: &mut BackendState,
        params: Value,
        actions: Vec<Vec<u8>>,
    ) -> Result<(Value, RuntimeRefineOutputV1), BackendError> {
        let (forwarded, prediction, service_id) = (|| -> Result<_, BackendError> {
        let service_id = required_u32(&params, "serviceId")?;
        let code_hash = parse_hash(required_str(&params, "serviceCodeHash")?)?;
        let record = state.registry.get(service_id)?.clone();
        if state.is_corrupt(service_id) {
            return Err(BackendError::ServiceCorrupt(service_id));
        }
        if record.code_hash != code_hash {
            return Err(BackendError::CodeHashMismatch);
        }
        let context = self.network.finalized_context()?;
        let network_domain = self.network.network_domain()?;
        if let Some(request_context) = params.get("context").and_then(Value::as_object) {
            let requested_block = request_context
                .get("blockHash")
                .and_then(Value::as_str)
                .map(parse_hash)
                .transpose()?
                .ok_or(BackendError::StaleContext)?;
            let requested_root = request_context
                .get("stateRoot")
                .and_then(Value::as_str)
                .map(parse_hash)
                .transpose()?
                .ok_or(BackendError::StaleContext)?;
            let requested_slot = request_context
                .get("slot")
                .and_then(Value::as_u64)
                .and_then(|slot| u32::try_from(slot).ok())
                .ok_or(BackendError::StaleContext)?;
            if requested_block != context.block_hash
                || requested_root != context.state_root
                || requested_slot != context.slot
            {
                return Err(BackendError::StaleContext);
            }
        }
        let pvm = self.loader.load_pvm(&record.application_artifact)?;

        let mut keys = Vec::new();
        for action in &actions {
            if let Ok(signed) = jamscript_runtime_core::decode_signed_action_v1(action) {
                if signed.network_domain != network_domain {
                    return Err(BackendError::WrongNetwork);
                }
                if signed.public_key.len() == 32 {
                    let mut sender = [0u8; 32];
                    sender.copy_from_slice(signed.public_key);
                    let nonce_key = jamscript_runtime_core::nonce_key(&sender);
                    if !keys.contains(&nonce_key) {
                        keys.push(nonce_key);
                    }
                }
            } else if let Ok(signed) = jamscript_runtime_core::decode_signed_action_v2(action) {
                if signed.network_domain != network_domain {
                    return Err(BackendError::WrongNetwork);
                }
                if let Ok(nonce_key) =
                    jamscript_runtime_core::ownership_nonce_key(&signed.controller)
                {
                    if !keys.contains(&nonce_key) {
                        keys.push(nonce_key);
                    }
                }
            }
        }
        let parent_root =
            managed_root_at(self.network.as_ref(), &context, service_id)?.unwrap_or(EMPTY_STATE_ROOT_V1);
        if state.current_root(service_id)? != parent_root {
            return Err(BackendError::StateNotMaterialized);
        }
        let mut external_keys = BTreeMap::<u32, Vec<Vec<u8>>>::new();
        for _ in 0..64 {
            let plan = StateAccessPlanV1::from_keys(&keys).map_err(BackendError::Wire)?;
            let witness = state
                .provider
                .build_witness(record.service_key, parent_root, &plan)
                .map_err(BackendError::Provider)?;
            let external_witnesses =
                build_external_witnesses(state, self.network.as_ref(), &context, &external_keys)?;
            let planned = pvm.plan_with_external_witness_and_network_domain_for_service_id(
                &actions,
                witness,
                external_witnesses.clone(),
                network_domain,
                Some(service_id),
            )?;
            let mut changed = false;
            for key in planned.local_access_keys {
                if !keys.contains(&key) {
                    keys.push(key);
                    changed = true;
                }
            }
            for (external_service_id, discovered_keys) in planned.external_access_keys {
                let keys_for_service = external_keys.entry(external_service_id).or_default();
                for key in discovered_keys {
                    if !keys_for_service.contains(&key) {
                        keys_for_service.push(key);
                        keys_for_service.sort();
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
        let plan = StateAccessPlanV1::from_keys(&keys).map_err(BackendError::Wire)?;
        let witness = state
            .provider
            .build_witness(record.service_key, parent_root, &plan)
            .map_err(BackendError::Provider)?;
        let external_witnesses =
            build_external_witnesses(state, self.network.as_ref(), &context, &external_keys)?;
        let input = RuntimeRefineInputV1 {
            version: RuntimeRefineInputV1::VERSION,
            managed_state: witness,
            external_state: external_witnesses,
            actions,
        };
        let action_count = input.actions.len();
        let encoded = input.encode().map_err(BackendError::Wire)?;
        let prediction = pvm.refine_encoded_with_network_domain_for_service_id(
            &encoded,
            network_domain,
            Some(service_id),
        )?;
        if prediction.receipts.len() != action_count {
            return Err(BackendError::Rpc(format!(
                "PVM returned {} action receipts for {} actions",
                prediction.receipts.len(),
                action_count
            )));
        }
        if prediction.parent_root != parent_root {
            return Err(BackendError::Rpc(
                "PVM parent root disagrees with chain".into(),
            ));
        }
        if env_u64("MINIJAM_E2E_DIAGNOSTICS", 0) == 1 {
            if let Ok(predicted_bytes) = prediction.encode() {
                eprintln!(
                    "PREDICTED_PARENT_ROOT={} PREDICTED_NEW_ROOT={} PREDICTED_OUTPUT_LEN={} PREDICTED_OUTPUT_BLAKE2={} PREDICTED_RECEIPT_COUNT={}",
                    hash_hex(&prediction.parent_root),
                    hash_hex(&prediction.new_root),
                    predicted_bytes.len(),
                    hash_hex(&service_runtime_core::blake2_256(&predicted_bytes)),
                    prediction.receipts.len(),
                );
            }
        }
        // Formal only accepts the current finalized anchor. Planning and local
        // refine can span multiple blocks, even if the witnessed state is stable.
        let submission_context = self.network.finalized_context()?;
        if submission_context != context {
            if params.get("context").is_some_and(Value::is_object)
                || submission_context.block_number <= context.block_number
                || submission_context.slot < context.slot
                || managed_root_at(self.network.as_ref(), &submission_context, service_id)?
                    .unwrap_or(EMPTY_STATE_ROOT_V1) != parent_root
            {
                return Err(BackendError::StaleContext);
            }
            for witness in &input.external_state {
                if managed_root_at(self.network.as_ref(), &submission_context, witness.service_id)?
                    != Some(witness.managed_state.parent_root)
                {
                    return Err(BackendError::StaleContext);
                }
            }
        }
        if prediction.transition_valid_until
            .is_some_and(|valid_until| u64::from(submission_context.slot) > valid_until)
        {
            return Err(BackendError::StaleContext);
        }
        let mut forwarded = params;
        forwarded["context"] = json!({
            "blockHash": hash_hex(&submission_context.block_hash),
            "stateRoot": hash_hex(&submission_context.state_root),
            "slot": submission_context.slot,
        });
        forwarded["payloadBase64"] = Value::String(BASE64.encode(&encoded));
        Ok((forwarded, prediction, service_id))
        })()
        .map_err(|error| match error {
            BackendError::StaleContext => BackendError::StaleContext,
            BackendError::GuestFault(fault) => BackendError::NotSubmittedGuestFault(fault),
            BackendError::PvmOutOfGas {
                service_id,
                code_hash,
                stage,
            } => BackendError::NotSubmittedPvmOutOfGas {
                service_id,
                code_hash,
                stage,
            },
            error => BackendError::NotSubmitted(error.to_string()),
        })?;
        // Errors from this call are ambiguous unless they are explicit
        // pre-acceptance rejections such as StaleContext or QueueFull.
        let mut response = self.network.submit_work(forwarded)?;
        let package_hash = response
            .get("packageHash")
            .and_then(Value::as_str)
            .map(parse_hash)
            .transpose()?
            .ok_or_else(|| BackendError::Rpc("Formal response omitted packageHash".into()))?;
        state.track_prediction(service_id, package_hash, prediction.clone())?;
        if let Some(object) = response.as_object_mut() {
            object.insert("packageHash".into(), Value::String(hash_hex(&package_hash)));
            object.insert(
                "prediction".into(),
                json!({
                    "parentRoot": hash_hex(&prediction.parent_root),
                    "newRoot": hash_hex(&prediction.new_root),
                }),
            );
        }
        Ok((response, prediction))
    }

    pub fn status(&self, state: &mut BackendState, params: Value) -> Result<Value, BackendError> {
        let mut result = self.network.work_status(params.clone())?;
        if let Some(object) = result.as_object_mut() {
            // MiniJAM only reports Work-level status and executionReceipt.  Do
            // not let an untrusted provider response, or a pre-import result,
            // expose an application receipt as canonical.
            object.remove("actionReceipts");
        }
        let Some(package) = params.get("packageHash").and_then(Value::as_str) else {
            return Ok(result);
        };
        let package_hash = parse_hash(package)?;
        let Some(service_id) = params
            .get("serviceId")
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
        else {
            return Ok(result);
        };
        let status = result
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if status != "imported" {
            return Ok(result);
        }

        let context = self.network.finalized_context()?;
        let canonical = self
            .network
            .service_storage_at(
                &context,
                service_id,
                service_runtime_core::MANAGED_STATE_COMMITMENT_KEY_V1,
            )?
            .and_then(|bytes| service_runtime_core::ManagedStateCommitmentV1::decode(&bytes).ok())
            .map(|commitment| commitment.root);
        if let Some(root) = canonical {
            let key = WorkKey {
                service_id,
                package_hash,
            };
            let expected = state.prediction(service_id, package_hash).cloned();
            if let Some(output) = expected.as_ref() {
                if root != output.parent_root && root != output.new_root {
                    state.pending.remove(&key);
                    return Err(BackendError::PredictionStale);
                }
            }
            state.finalized_contexts.insert(service_id, context.clone());
            state.materialize_if_canonical(key, root)?;

            // Only the predicted transition's new root confirms that these
            // application receipts are canonical.  The parent-root case is
            // retained for the existing materialization race handling, but it
            // must not publish receipts for a transition that is not canonical.
            if let Some(output) = expected {
                if root == output.new_root {
                    if let Some(object) = result.as_object_mut() {
                        object.insert(
                            "actionReceipts".into(),
                            canonical_action_receipts(&output.receipts),
                        );
                    }
                }
            }
        }
        Ok(result)
    }
}

fn canonical_action_receipts(receipts: &[service_runtime_core::ActionReceiptV1]) -> Value {
    Value::Array(
        receipts
            .iter()
            .map(|receipt| {
                let status = match receipt.status {
                    service_runtime_core::ActionStatusV1::Applied => "applied",
                    service_runtime_core::ActionStatusV1::Failed => "failed",
                    service_runtime_core::ActionStatusV1::Rejected => "rejected",
                };
                json!({
                    "actionHash": hash_hex(&receipt.action_hash),
                    "status": status,
                    "errorCode": receipt.error_code,
                })
            })
            .collect(),
    )
}

fn managed_root_at(
    network: &dyn BackendNetwork,
    context: &FinalizedContextV1,
    service_id: u32,
) -> Result<Option<StateRoot>, BackendError> {
    network
        .service_storage_at(
            context,
            service_id,
            service_runtime_core::MANAGED_STATE_COMMITMENT_KEY_V1,
        )?
        .map(|bytes| {
            service_runtime_core::ManagedStateCommitmentV1::decode(&bytes)
                .map(|commitment| commitment.root)
                .map_err(BackendError::Wire)
        })
        .transpose()
}

fn build_external_witnesses(
    state: &BackendState,
    network: &dyn BackendNetwork,
    context: &FinalizedContextV1,
    requested: &BTreeMap<u32, Vec<Vec<u8>>>,
) -> Result<Vec<service_runtime_core::ExternalStateWitnessV1>, BackendError> {
    requested
        .iter()
        .map(|(service_id, keys)| {
            let record = state.registry.get(*service_id)?.clone();
            let root = managed_root_at(network, context, *service_id)?
                .ok_or_else(|| {
                    BackendError::Rpc(format!(
                        "external Service {service_id} has no finalized managed-state commitment"
                    ))
                })?;
            if state.current_root(*service_id)? != root {
                return Err(BackendError::StateNotMaterialized);
            }
            let access_plan = StateAccessPlanV1::from_keys(keys).map_err(BackendError::Wire)?;
            let managed_state = state
                .provider
                .build_witness(record.service_key, root, &access_plan)
                .map_err(BackendError::Provider)?;
            Ok(service_runtime_core::ExternalStateWitnessV1 {
                service_id: *service_id,
                managed_state,
            })
        })
        .collect()
}

impl<T> MiniJamNetworkGateway<T> {
    pub fn new(transport: T, node_rpc: impl Into<String>, formal_rpc: impl Into<String>) -> Self {
        Self {
            transport,
            node_rpc: node_rpc.into(),
            formal_rpc: formal_rpc.into(),
            timeout: Duration::from_secs(30),
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

impl<T: JsonRpcTransport + Send + Sync> BackendNetwork for MiniJamNetworkGateway<T> {
    fn genesis_hash(&self) -> Result<StateRoot, BackendError> {
        let value = self
            .transport
            .call(
                &self.node_rpc,
                "chain_getBlockHash",
                json!([0]),
                self.timeout,
                false,
            )
            .map_err(|error| BackendError::Rpc(error.message))?;
        parse_hash(
            value
                .as_str()
                .ok_or_else(|| BackendError::Rpc("genesis RPC returned no hash".into()))?,
        )
    }

    fn finalized_context(&self) -> Result<FinalizedContextV1, BackendError> {
        let value = self
            .transport
            .call(
                &self.node_rpc,
                "minijam_getFinalizedContext",
                json!([]),
                self.timeout,
                false,
            )
            .map_err(|error| BackendError::Rpc(error.message))?;
        Ok(FinalizedContextV1 {
            block_hash: parse_hash(
                value
                    .get("blockHash")
                    .and_then(Value::as_str)
                    .ok_or_else(|| BackendError::Rpc("finalized context lacks blockHash".into()))?,
            )?,
            block_number: value
                .get("blockNumber")
                .and_then(Value::as_u64)
                .and_then(|number| u32::try_from(number).ok())
                .ok_or_else(|| BackendError::Rpc("finalized context lacks blockNumber".into()))?,
            state_root: parse_hash(
                value
                    .get("stateRoot")
                    .and_then(Value::as_str)
                    .ok_or_else(|| BackendError::Rpc("finalized context lacks stateRoot".into()))?,
            )?,
            slot: value
                .get("slot")
                .and_then(Value::as_u64)
                .and_then(|slot| u32::try_from(slot).ok())
                .ok_or_else(|| BackendError::Rpc("finalized context lacks slot".into()))?,
        })
    }

    fn best_context(&self) -> Result<FinalizedContextV1, BackendError> {
        // Pin the best hash first, then fetch that exact header. The tuple
        // remains internally consistent even if the head moves meanwhile.
        let best_hash = self
            .transport
            .call(
                &self.node_rpc,
                "chain_getBlockHash",
                json!([]),
                self.timeout,
                false,
            )
            .map_err(|_| BackendError::BestContextUnavailable)?;
        let block_hash = parse_hash(
            best_hash
                .as_str()
                .ok_or(BackendError::BestContextUnavailable)?,
        )
        .map_err(|_| BackendError::BestContextUnavailable)?;
        let header = self
            .transport
            .call(
                &self.node_rpc,
                "chain_getHeader",
                json!([hash_hex(&block_hash)]),
                self.timeout,
                false,
            )
            .map_err(|_| BackendError::BestContextUnavailable)?;
        let block_number = header
            .get("number")
            .and_then(Value::as_str)
            .and_then(|number| u32::from_str_radix(number.trim_start_matches("0x"), 16).ok())
            .ok_or(BackendError::BestContextUnavailable)?;
        let state_root = parse_hash(
            header
                .get("stateRoot")
                .and_then(Value::as_str)
                .ok_or(BackendError::BestContextUnavailable)?,
        )
        .map_err(|_| BackendError::BestContextUnavailable)?;
        Ok(FinalizedContextV1 {
            block_hash,
            block_number,
            state_root,
            slot: block_number,
        })
    }

    fn context_at(&self, block_hash: StateRoot) -> Result<FinalizedContextV1, BackendError> {
        let value = self
            .transport
            .call(
                &self.node_rpc,
                "chain_getHeader",
                json!([hash_hex(&block_hash)]),
                self.timeout,
                false,
            )
            .map_err(|error| BackendError::Rpc(error.message))?;
        let number = value
            .get("number")
            .and_then(Value::as_str)
            .and_then(|number| u32::from_str_radix(number.trim_start_matches("0x"), 16).ok())
            .ok_or_else(|| BackendError::Rpc("context header lacks a valid number".into()))?;
        let state_root = parse_hash(
            value
                .get("stateRoot")
                .and_then(Value::as_str)
                .ok_or_else(|| BackendError::Rpc("context header lacks stateRoot".into()))?,
        )?;
        let canonical_hash = self
            .transport
            .call(
                &self.node_rpc,
                "chain_getBlockHash",
                json!([number]),
                self.timeout,
                false,
            )
            .map_err(|_| BackendError::StaleContext)?;
        if canonical_hash.as_str().map(parse_hash).transpose()? != Some(block_hash) {
            return Err(BackendError::StaleContext);
        }
        Ok(FinalizedContextV1 {
            block_hash,
            block_number: number,
            state_root,
            slot: number,
        })
    }

    fn service_info(
        &self,
        context: &FinalizedContextV1,
        service_id: u32,
    ) -> Result<Option<ChainServiceInfoV1>, BackendError> {
        let value = self
            .transport
            .call(
                &self.node_rpc,
                "minijam_getServiceInfoAt",
                json!([hash_hex(&context.block_hash), service_id]),
                self.timeout,
                false,
            )
            .map_err(|error| BackendError::Rpc(error.message))?;
        let Some(encoded) = value.as_str() else {
            return Ok(None);
        };
        let service_info = decode_minijam_state_value(&decode_hex(encoded)?)?;
        let mut service_info_input = service_info.as_slice();
        let (
            _version,
            code_hash,
            _balance,
            _min_item_gas,
            _min_memo_gas,
            _bytes,
            _deposit_offset,
            _items,
            _creation_slot,
            _last_accumulation_slot,
            _parent_service,
        ) = <(u8, [u8; 32], u64, u64, u64, u64, u64, u32, u32, u32, u32) as JamDecode>::decode(
            &mut service_info_input,
        )
        .map_err(|error| BackendError::Rpc(format!("invalid JAM ServiceInfo: {error}")))?;
        if !service_info_input.is_empty() {
            return Err(BackendError::Rpc(
                "trailing bytes after JAM ServiceInfo".into(),
            ));
        }
        Ok(Some(ChainServiceInfoV1 {
            service_id,
            code_hash,
        }))
    }

    fn service_storage_at(
        &self,
        context: &FinalizedContextV1,
        service_id: u32,
        key: &[u8],
    ) -> Result<Option<Vec<u8>>, BackendError> {
        let value = self
            .transport
            .call(
                &self.node_rpc,
                "minijam_getServiceStorageAt",
                json!([hash_hex(&context.block_hash), service_id, hash_hex(key)]),
                self.timeout,
                false,
            )
            .map_err(|error| BackendError::Rpc(error.message))?;
        value
            .as_str()
            .map(decode_hex)
            .transpose()?
            .map(|bytes| decode_minijam_state_value(&bytes))
            .transpose()
    }

    fn service_code(
        &self,
        context: &FinalizedContextV1,
        service_id: u32,
        code_hash: StateRoot,
    ) -> Result<Option<Vec<u8>>, BackendError> {
        let value = self
            .transport
            .call(
                &self.node_rpc,
                "minijam_getServicePreimageAt",
                json!([
                    hash_hex(&context.block_hash),
                    service_id,
                    hash_hex(&code_hash)
                ]),
                self.timeout,
                false,
            )
            .map_err(|error| BackendError::Rpc(error.message))?;
        value
            .as_str()
            .map(decode_hex)
            .transpose()?
            .map(|bytes| decode_minijam_state_value(&bytes))
            .transpose()
    }

    fn submit_work(&self, params: Value) -> Result<Value, BackendError> {
        self.transport
            .call(
                &self.formal_rpc,
                "minijam_submitWorkV1",
                params,
                self.timeout,
                true,
            )
            .map_err(|error| {
                if error.message == "stale finalized context" {
                    BackendError::StaleContext
                } else if error.code == ErrorCode::DeploymentRejected {
                    BackendError::NotSubmitted(format!("Formal rejected Work: {}", error.message))
                } else {
                    BackendError::Rpc(error.message)
                }
            })
    }

    fn work_status(&self, params: Value) -> Result<Value, BackendError> {
        let mut formal_params = params;
        if let Value::Object(object) = &mut formal_params {
            object.remove("serviceId");
        }
        self.transport
            .call(
                &self.formal_rpc,
                "minijam_getWorkStatusV1",
                formal_params,
                self.timeout,
                false,
            )
            .map_err(|error| {
                if error.message == "work not found" {
                    BackendError::WorkNotFound
                } else {
                    BackendError::Rpc(error.message)
                }
            })
    }
}

impl<T: JsonRpcTransport + Send + Sync> BackendWorkGateway for MiniJamNetworkGateway<T> {
    fn submit_work(&self, params: Value) -> Result<Value, BackendError> {
        <Self as BackendNetwork>::submit_work(self, params)
    }

    fn work_status(&self, params: Value) -> Result<Value, BackendError> {
        <Self as BackendNetwork>::work_status(self, params)
    }
}

#[derive(Default)]
pub struct UnconfiguredWorkGateway;

impl BackendWorkGateway for UnconfiguredWorkGateway {
    fn submit_work(&self, _params: Value) -> Result<Value, BackendError> {
        Err(BackendError::Rpc("work gateway is not configured".into()))
    }

    fn work_status(&self, _params: Value) -> Result<Value, BackendError> {
        Err(BackendError::Rpc("work gateway is not configured".into()))
    }
}

/// One application-facing JSON-RPC surface for a multi-Service backend.
/// Network adapters supply [`BackendWorkGateway`] while this handler keeps
/// node/Formal topology and Service identity out of frontend configuration.
pub struct BackendRpcHandler {
    pub state: std::sync::Mutex<BackendState>,
    work: Arc<dyn BackendWorkGateway>,
    transactions: TransactionCoordinator,
    registration_validator: Option<Arc<dyn ServiceRegistrationValidator>>,
    artifact_loader: Option<Arc<dyn ApplicationArtifactLoader>>,
    pvm_loader: Option<Arc<PvmArtifactLoader>>,
    artifact_store: Option<Arc<dyn ArtifactStore>>,
    persistence: Option<Arc<DiskBackendStore>>,
    database: Option<Arc<BackendDatabase>>,
    network: Option<Arc<dyn BackendNetwork>>,
    dynamic_pvm_services: bool,
    admin_token: Option<String>,
}

impl BackendRpcHandler {
    pub fn new(state: BackendState, work: Arc<dyn BackendWorkGateway>) -> Self {
        Self {
            state: std::sync::Mutex::new(state),
            work,
            transactions: TransactionCoordinator::new(),
            registration_validator: None,
            artifact_loader: None,
            pvm_loader: None,
            artifact_store: None,
            persistence: None,
            database: None,
            network: None,
            dynamic_pvm_services: false,
            admin_token: None,
        }
    }

    pub fn with_registration_validator(
        mut self,
        validator: Arc<dyn ServiceRegistrationValidator>,
    ) -> Self {
        self.registration_validator = Some(validator);
        self
    }

    pub fn with_artifact_loader(mut self, loader: Arc<dyn ApplicationArtifactLoader>) -> Self {
        self.artifact_loader = Some(loader);
        self
    }

    pub fn with_pvm_artifact_loader(mut self, loader: Arc<PvmArtifactLoader>) -> Self {
        self.artifact_loader = Some(loader.clone());
        self.pvm_loader = Some(loader);
        self.dynamic_pvm_services = true;
        self
    }

    pub fn with_artifact_store(mut self, store: Arc<dyn ArtifactStore>) -> Self {
        self.artifact_store = Some(store);
        self
    }

    pub fn with_persistence(mut self, store: Arc<DiskBackendStore>) -> Self {
        self.persistence = Some(store);
        self
    }

    pub fn with_database(mut self, database: Arc<BackendDatabase>) -> Self {
        self.database = Some(database);
        self
    }

    pub fn with_network(mut self, network: Arc<dyn BackendNetwork>) -> Self {
        self.network = Some(network);
        self
    }

    /// Require an internal control-plane token for Service registration. A
    /// handler without a token deliberately rejects registration rather than
    /// exposing an unrestricted public write API.
    pub fn with_admin_token(mut self, token: impl Into<String>) -> Self {
        self.admin_token = Some(token.into());
        self
    }

    pub fn handle(&self, method: &str, params: Value) -> Result<Value, BackendError> {
        match method {
            "chain_getBlockHash" => self.chain_get_block_hash(params),
            "minijam_getFinalizedContext" => self.finalized_context(),
            "minijam_getBestContext" => self.best_context(),
            "minijam_getServiceStorageAt" => self.service_storage_at(params),
            "minijam_getServiceInfoAt" => self.service_info_at(params),
            "jamscript_getCapabilitiesV1" => Ok(serde_json::to_value(self.capabilities())
                .map_err(|error| BackendError::Rpc(error.to_string()))?),
            "jamscript_listServicesV1" => self.list_services(),
            "jamscript_registerServiceV1" => self.register_service(params),
            "jamscript_getServiceV1" => self.get_service(params),
            "jamscript_putArtifactV1" => self.put_artifact(params),
            "minijam_submitWorkV1" => self.submit_work(params),
            "minijam_getWorkStatusV1" => self.work_status(params),
            "jamscript_submitTransactionV1" => self.submit_transaction(params),
            "jamscript_getTransactionStatusV1" => self.transaction_status(params),
            "jamscript_getCoordinatorStatusV1" => self.coordinator_status(params),
            "minijam_getManagedStateV1" => self.get_managed_state(params),
            "jamscript_getStateV1" => self.get_state(params, false),
            "jamscript_getStateProofV1" => self.get_state(params, true),
            "jamscript_getServiceStateStatusV1" => self.get_state_status(params),
            "jamscript_getPredictionV1" => self.get_prediction(params),
            _ => Err(BackendError::Rpc(format!("method not found: {method}"))),
        }
    }

    fn capabilities(&self) -> CapabilitiesJson {
        let mut capabilities = CapabilitiesJson::from(CapabilitiesV1 {
            dynamic_pvm_services: self.dynamic_pvm_services,
            ..CapabilitiesV1::default()
        });
        let lifecycle_tracking_available = self.network.is_some() && self.pvm_loader.is_some();
        capabilities.best_chain_tracking = lifecycle_tracking_available;
        capabilities.strict_finalized_receipts = lifecycle_tracking_available;
        capabilities
    }

    fn chain_get_block_hash(&self, params: Value) -> Result<Value, BackendError> {
        let number = params
            .as_array()
            .and_then(|values| values.first())
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if number != 0 {
            return Err(BackendError::Rpc(
                "only genesis hash is exposed by the backend".into(),
            ));
        }
        let network = self
            .network
            .as_ref()
            .ok_or_else(|| BackendError::Rpc("network gateway is not configured".into()))?;
        Ok(Value::String(hash_hex(&network.genesis_hash()?)))
    }

    fn finalized_context(&self) -> Result<Value, BackendError> {
        let network = self
            .network
            .as_ref()
            .ok_or_else(|| BackendError::Rpc("network gateway is not configured".into()))?;
        let context = network.finalized_context()?;
        Ok(json!({
            "blockHash": hash_hex(&context.block_hash),
            "blockNumber": context.block_number,
            "stateRoot": hash_hex(&context.state_root),
            "slot": context.slot,
            "contextType": "finalized",
        }))
    }

    fn best_context(&self) -> Result<Value, BackendError> {
        let network = self
            .network
            .as_ref()
            .ok_or_else(|| BackendError::Rpc("network gateway is not configured".into()))?;
        let context = network.best_context()?;
        Ok(json!({
            "blockHash": hash_hex(&context.block_hash),
            "blockNumber": context.block_number,
            "stateRoot": hash_hex(&context.state_root),
            "slot": context.slot,
            "contextType": "best",
        }))
    }

    fn service_storage_at(&self, params: Value) -> Result<Value, BackendError> {
        let values = params
            .as_array()
            .ok_or_else(|| BackendError::Rpc("service storage params must be an array".into()))?;
        let block_hash = values
            .first()
            .and_then(Value::as_str)
            .ok_or_else(|| BackendError::Rpc("block hash is required".into()))?;
        let block_hash = parse_hash(block_hash)?;
        let service_id = values
            .get(1)
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
            .ok_or_else(|| BackendError::Rpc("serviceId must be a u32".into()))?;
        let key = decode_hex(
            values
                .get(2)
                .and_then(Value::as_str)
                .ok_or_else(|| BackendError::Rpc("storage key is required".into()))?,
        )?;
        let network = self
            .network
            .as_ref()
            .ok_or_else(|| BackendError::Rpc("network gateway is not configured".into()))?;
        let context = network.context_at(block_hash)?;
        let value = network.service_storage_at(&context, service_id, &key)?;
        let encoded = value
            .as_deref()
            .map(encode_minijam_state_value)
            .transpose()?;
        Ok(encoded
            .map(|bytes| Value::String(hash_hex(&bytes)))
            .unwrap_or(Value::Null))
    }

    fn service_info_at(&self, params: Value) -> Result<Value, BackendError> {
        let values = params
            .as_array()
            .ok_or_else(|| BackendError::Rpc("service info params must be an array".into()))?;
        let block_hash = values
            .first()
            .and_then(Value::as_str)
            .ok_or_else(|| BackendError::Rpc("block hash is required".into()))?;
        let block_hash = parse_hash(block_hash)?;
        let service_id = values
            .get(1)
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
            .ok_or_else(|| BackendError::Rpc("serviceId must be a u32".into()))?;
        let network = self
            .network
            .as_ref()
            .ok_or_else(|| BackendError::Rpc("network gateway is not configured".into()))?;
        let context = network.context_at(block_hash)?;
        Ok(network
            .service_info(&context, service_id)?
            .map(|info| Value::String(hash_hex(&info.code_hash)))
            .unwrap_or(Value::Null))
    }

    /// Handle a complete JSON-RPC 2.0 body. HTTP servers can use this method
    /// directly, and tests can exercise the same public contract in-process.
    pub fn handle_json(&self, body: &[u8]) -> Vec<u8> {
        let response = match serde_json::from_slice::<RpcRequest>(body) {
            Ok(request) => match self.handle(&request.method, request.params) {
                Ok(result) => json!({"jsonrpc":"2.0","id":request.id,"result":result}),
                Err(error) => json!({
                    "jsonrpc":"2.0",
                    "id":request.id,
                    "error": rpc_error(&error),
                }),
            },
            Err(error) => json!({
                "jsonrpc":"2.0",
                "id":Value::Null,
                "error":{"code":-32600,"message":error.to_string()},
            }),
        };
        response.to_string().into_bytes()
    }

    fn list_services(&self) -> Result<Value, BackendError> {
        let state = self
            .state
            .lock()
            .map_err(|_| BackendError::Rpc("state lock poisoned".into()))?;
        state
            .registry
            .iter()
            .map(service_json)
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array)
    }

    fn register_service(&self, params: Value) -> Result<Value, BackendError> {
        let object = params
            .as_object()
            .ok_or_else(|| BackendError::Rpc("registration params must be an object".into()))?;
        if object.get("serviceKey").is_none() || object.get("codeHash").is_none() {
            return self.discover_service(params);
        }
        let supplied_token = object.get("adminToken").and_then(Value::as_str);
        if self
            .admin_token
            .as_deref()
            .is_none_or(|token| supplied_token != Some(token))
        {
            return Err(BackendError::Rpc(
                "Service registration requires the backend control-plane token".into(),
            ));
        }
        let record = parse_service_record(&params)?;
        if let Some(expected_domain) = record.deployment.network_domain {
            if let Some(network) = &self.network {
                if expected_domain != network.network_domain()? {
                    return Err(BackendError::WrongNetwork);
                }
            }
        }
        if let Some(validator) = &self.registration_validator {
            validator.validate(&record)?;
        }
        let planner = self
            .artifact_loader
            .as_ref()
            .map(|loader| {
                loader
                    .load(&record.application_artifact)
                    .map_err(BackendError::Planner)
            })
            .transpose()?;
        let mut state = self
            .state
            .lock()
            .map_err(|_| BackendError::Rpc("state lock poisoned".into()))?;
        if let Ok(existing) = state.registry.get(record.service_id) {
            let upgrade = object
                .get("allowUpgrade")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if existing.service_key != record.service_key || !upgrade {
                return Err(BackendError::Rpc(
                    "Service is already registered; use an explicit validated upgrade".into(),
                ));
            }
        }
        state.register(record.clone())?;
        if let Some(planner) = planner {
            state.register_planner(record.service_id, planner)?;
        }
        if let Some(store) = &self.persistence {
            store.persist_registry(&state.registry)?;
        }
        state.persist_service(&record)?;
        service_json(&record)
    }

    fn discover_service(&self, params: Value) -> Result<Value, BackendError> {
        let service_id = required_u32(&params, "serviceId")?;
        let network = self
            .network
            .as_ref()
            .ok_or_else(|| BackendError::Rpc("network gateway is not configured".into()))?;
        let context = network.finalized_context()?;
        let network_domain = network.network_domain()?;
        let chain = network
            .service_info(&context, service_id)?
            .ok_or(BackendError::UnknownService)?;
        if let Some(expected_code_hash) = params
            .get("expectedCodeHash")
            .and_then(Value::as_str)
            .map(parse_hash)
            .transpose()?
        {
            if expected_code_hash != chain.code_hash {
                return Err(BackendError::CodeHashMismatch);
            }
        }
        let expected_digest = params
            .get("artifactDigest")
            .or_else(|| params.get("plannerArtifactDigest"))
            .and_then(Value::as_str)
            .map(parse_hash)
            .transpose()?;
        let store = self
            .artifact_store
            .as_ref()
            .ok_or_else(|| BackendError::Rpc("artifact store is not configured".into()))?;
        let digest = if let Some(digest) = expected_digest {
            if !store.contains(digest)? {
                let bytes = network
                    .service_code(&context, service_id, chain.code_hash)?
                    .ok_or(BackendError::ArtifactNotFound)?;
                store.put_verified(digest, &bytes)?;
            }
            digest
        } else {
            let bytes = network
                .service_code(&context, service_id, chain.code_hash)?
                .ok_or(BackendError::ArtifactNotFound)?;
            let digest = service_runtime_core::blake2_256(&bytes);
            store.put_verified(digest, &bytes)?;
            digest
        };
        let artifact = ApplicationArtifactRef {
            digest,
            format: ArtifactFormat::JamScriptPvmV1,
        };
        let loader = self
            .artifact_loader
            .as_ref()
            .ok_or_else(|| BackendError::Rpc("dynamic PVM loader is not configured".into()))?;
        if let Some(canonical_hash) = loader
            .canonical_code_hash(&artifact)
            .map_err(BackendError::Planner)?
        {
            if canonical_hash != chain.code_hash {
                return Err(BackendError::CodeHashMismatch);
            }
        }
        let metadata = loader
            .metadata(&artifact)
            .map_err(BackendError::Planner)?
            .ok_or(BackendError::InvalidMetadata)?;
        if let Some(expected) = params.get("serviceKey").and_then(Value::as_str) {
            if metadata.service_key != ServiceKeyV1::new(parse_hash(expected)?) {
                return Err(BackendError::ServiceKeyMismatch);
            }
        }
        let record = ServiceRecord {
            service_id,
            service_key: metadata.service_key,
            code_hash: chain.code_hash,
            abi_version: metadata.abi_version,
            application_artifact: artifact,
            deployment: DeploymentMetadata {
                network_domain: Some(network_domain),
                ..DeploymentMetadata::default()
            },
        };
        let planner = loader
            .load(&record.application_artifact)
            .map_err(BackendError::Planner)?;
        let allow_upgrade = params
            .get("allowUpgrade")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut state = self
            .state
            .lock()
            .map_err(|_| BackendError::Rpc("state lock poisoned".into()))?;
        if let Ok(existing) = state.registry.get(service_id) {
            if existing.service_key != record.service_key || !allow_upgrade {
                return Err(BackendError::Rpc(
                    "Service is already registered; use an explicit validated upgrade".into(),
                ));
            }
        }
        state.register(record.clone())?;
        state.register_planner(service_id, planner)?;
        if let Some(store) = &self.persistence {
            store.persist_registry(&state.registry)?;
        }
        state.persist_service(&record)?;
        service_json(&record)
    }

    fn get_service(&self, params: Value) -> Result<Value, BackendError> {
        let service_id = required_u32(&params, "serviceId")?;
        let state = self
            .state
            .lock()
            .map_err(|_| BackendError::Rpc("state lock poisoned".into()))?;
        let record = state.registry.get(service_id)?;
        service_json(record)
    }

    fn readiness(&self) -> Result<(), BackendError> {
        let state = self
            .state
            .lock()
            .map_err(|_| BackendError::Rpc("state lock poisoned".into()))?;
        if let Some(store) = &self.artifact_store {
            if let Some(root) = store.root() {
                if !root.is_dir() {
                    return Err(BackendError::ArtifactStore(
                        "artifact store is unavailable".into(),
                    ));
                }
            }
        }
        drop(state);
        if let Some(network) = &self.network {
            network.finalized_context()?;
        }
        Ok(())
    }

    fn put_artifact(&self, params: Value) -> Result<Value, BackendError> {
        ArtifactFormat::parse(required_str(&params, "format")?)?;
        let digest = parse_hash(required_str(&params, "digest")?)?;
        let encoded = required_str(&params, "bytesBase64")?;
        let bytes = BASE64
            .decode(encoded)
            .map_err(|error| BackendError::Rpc(format!("invalid bytesBase64: {error}")))?;
        let store = self
            .artifact_store
            .as_ref()
            .ok_or_else(|| BackendError::Rpc("artifact store is not configured".into()))?;
        let size = store.put_verified(digest, &bytes)?;
        Ok(json!({
            "format": ArtifactFormat::WIRE_NAME,
            "digest": hash_hex(&digest),
            "size": size,
            "idempotent": true,
        }))
    }

    fn get_managed_state(&self, params: Value) -> Result<Value, BackendError> {
        let service_id = required_u32(&params, "serviceId")?;
        let root = parse_hash(required_str(&params, "stateRoot")?)?;
        let key = BASE64
            .decode(required_str(&params, "keyBase64")?)
            .map_err(|error| BackendError::Rpc(format!("invalid keyBase64: {error}")))?;
        let requested_context = params.get("context");
        let mut response_context = None;
        if let Some(requested_context) = requested_context {
            let context_kind = required_str(requested_context, "contextType")?;
            if !matches!(context_kind, "best" | "finalized") {
                return Err(BackendError::Rpc("INVALID_CONTEXT_TYPE".into()));
            }
            let block_hash = parse_hash(required_str(requested_context, "blockHash")?)?;
            let supplied_number = required_u32(requested_context, "blockNumber")?;
            let supplied_root = parse_hash(required_str(requested_context, "stateRoot")?)?;
            let supplied_slot = required_u32(requested_context, "slot")?;
            let network = self
                .network
                .as_ref()
                .ok_or_else(|| BackendError::Rpc("network gateway is not configured".into()))?;
            let actual = network.context_at(block_hash)?;
            if actual.block_number != supplied_number
                || actual.state_root != supplied_root
                || actual.slot != supplied_slot
            {
                return Err(BackendError::StaleContext);
            }
            if context_kind == "finalized"
                && actual.block_number > network.finalized_context()?.block_number
            {
                return Err(BackendError::StaleContext);
            }
            let commitment = network.service_storage_at(
                &actual,
                service_id,
                service_runtime_core::MANAGED_STATE_COMMITMENT_KEY_V1,
            )?;
            let committed_root = commitment
                .map(|bytes| {
                    service_runtime_core::ManagedStateCommitmentV1::decode(&bytes)
                        .map(|commitment| commitment.root)
                        .map_err(BackendError::Wire)
                })
                .transpose()?
                .unwrap_or(EMPTY_STATE_ROOT_V1);
            if committed_root != root {
                return Err(BackendError::StaleContext);
            }
            response_context = Some((context_kind.to_owned(), actual));
        }
        let mut state = self
            .state
            .lock()
            .map_err(|_| BackendError::Rpc("state lock poisoned".into()))?;
        let service_key = state.registry.get(service_id)?.service_key;
        if !state.provider.contains_root(service_key, root)
            && (response_context.is_none()
                || !state.materialize_prediction_snapshot(service_id, root)?)
        {
            return Err(BackendError::Provider(ProviderError::UnavailableRoot));
        }
        let response = state
            .provider
            .get(service_key, root, &key)
            .map_err(BackendError::Provider)?;
        let mut output = query_json(service_id, &response)?;
        if let Some((kind, context)) = response_context {
            output["context"] = json!({
                "blockHash": hash_hex(&context.block_hash),
                "blockNumber": context.block_number,
                "stateRoot": hash_hex(&context.state_root),
                "slot": context.slot,
                "contextType": kind,
            });
        }
        Ok(output)
    }

    fn canonical_state_root(
        &self,
        service_id: u32,
    ) -> Result<(Option<FinalizedContextV1>, StateRoot), BackendError> {
        let Some(network) = &self.network else {
            let state = self
                .state
                .lock()
                .map_err(|_| BackendError::Rpc("state lock poisoned".into()))?;
            return Ok((None, state.current_root(service_id)?));
        };
        let context = network.finalized_context()?;
        let root = network
            .service_storage_at(
                &context,
                service_id,
                service_runtime_core::MANAGED_STATE_COMMITMENT_KEY_V1,
            )?
            .map(|bytes| {
                service_runtime_core::ManagedStateCommitmentV1::decode(&bytes)
                    .map(|commitment| commitment.root)
                    .map_err(BackendError::Wire)
            })
            .transpose()?
            .unwrap_or(EMPTY_STATE_ROOT_V1);
        Ok((Some(context), root))
    }

    fn get_state(&self, params: Value, with_proof: bool) -> Result<Value, BackendError> {
        let service_id = required_u32(&params, "serviceId")?;
        let key = BASE64
            .decode(required_str(&params, "keyBase64")?)
            .map_err(|error| BackendError::Rpc(format!("invalid keyBase64: {error}")))?;
        let (service_key, materialized_root) = {
            let state = self
                .state
                .lock()
                .map_err(|_| BackendError::Rpc("state lock poisoned".into()))?;
            let record = state.registry.get(service_id)?;
            (record.service_key, state.current_root(service_id)?)
        };
        let (context, canonical_root) = self.canonical_state_root(service_id)?;
        if materialized_root != canonical_root {
            return Err(BackendError::StateNotMaterialized);
        }
        let state = self
            .state
            .lock()
            .map_err(|_| BackendError::Rpc("state lock poisoned".into()))?;
        if state.current_root(service_id)? != canonical_root {
            return Err(BackendError::StateNotMaterialized);
        }
        let response = state
            .provider
            .get(service_key, canonical_root, &key)
            .map_err(BackendError::Provider)?;
        let mut output = query_json(service_id, &response)?;
        if !with_proof {
            output
                .as_object_mut()
                .expect("query_json always returns an object")
                .remove("proofBase64");
        }
        if let Some(context) = context {
            output["context"] = json!({
                "blockHash": hash_hex(&context.block_hash),
                "blockNumber": context.block_number,
                "stateRoot": hash_hex(&context.state_root),
                "slot": context.slot,
            });
            output["finalizedContext"] = output["context"].clone();
        }
        output["serviceKey"] = Value::String(hash_hex(service_key.as_bytes()));
        output["managedStateRoot"] = Value::String(hash_hex(&canonical_root));
        Ok(output)
    }

    fn get_state_status(&self, params: Value) -> Result<Value, BackendError> {
        let service_id = required_u32(&params, "serviceId")?;
        let (context, canonical_root) = self.canonical_state_root(service_id)?;
        let state = self
            .state
            .lock()
            .map_err(|_| BackendError::Rpc("state lock poisoned".into()))?;
        state.registry.get(service_id)?;
        let corrupt = state.is_corrupt(service_id);
        let state_root = if corrupt {
            None
        } else {
            Some(state.current_root(service_id)?)
        };
        let materialized = state_root == Some(canonical_root);
        let mut output = json!({
            "serviceId": service_id,
            "serviceKey": hash_hex(state.registry.resolve_key(service_id)?.as_bytes()),
            "stateRoot": state_root.map(|root| hash_hex(&root)),
            "materializedRoot": state_root.map(|root| hash_hex(&root)),
            "canonicalRoot": hash_hex(&canonical_root),
            "sequence": state.state_sequence(service_id)?,
            "materialized": materialized,
            "synced": materialized,
            "status": if corrupt { "corrupt" } else if materialized { "ready" } else { "not_materialized" },
        });
        if let Some(context) = context {
            output["finalizedBlockHash"] = Value::String(hash_hex(&context.block_hash));
            output["context"] = json!({
                "blockHash": hash_hex(&context.block_hash),
                "blockNumber": context.block_number,
                "stateRoot": hash_hex(&context.state_root),
                "slot": context.slot,
            });
            output["finalizedContext"] = output["context"].clone();
        }
        Ok(output)
    }

    fn submit_work(&self, params: Value) -> Result<Value, BackendError> {
        let service_id = required_u32(&params, "serviceId")?;
        let service_code_hash = parse_hash(required_str(&params, "serviceCodeHash")?)?;
        if let (Some(network), Some(loader)) = (&self.network, &self.pvm_loader) {
            let needs_discovery = self
                .state
                .lock()
                .map_err(|_| BackendError::Rpc("state lock poisoned".into()))?
                .registry
                .get(service_id)
                .is_err();
            if needs_discovery {
                self.discover_service(json!({
                    "serviceId": service_id,
                    "artifactDigest": params.get("artifactDigest"),
                }))?;
            }
            let mut state = self
                .state
                .lock()
                .map_err(|_| BackendError::Rpc("state lock poisoned".into()))?;
            return BackendEngine::new(Arc::clone(network), Arc::clone(loader))
                .submit(&mut state, params);
        }
        let state = self
            .state
            .lock()
            .map_err(|_| BackendError::Rpc("state lock poisoned".into()))?;
        let record = state.registry.get(service_id)?;
        if record.code_hash != service_code_hash {
            return Err(BackendError::Rpc("Service code hash mismatch".into()));
        }
        drop(state);
        self.work.submit_work(params)
    }

    fn submit_transaction(&self, params: Value) -> Result<Value, BackendError> {
        let service_id = required_u32(&params, "serviceId")?;
        let service_code_hash = parse_hash(required_str(&params, "serviceCodeHash")?)?;
        if self.network.is_none() || self.pvm_loader.is_none() {
            return Err(BackendError::Rpc(
                "transaction coordinator is not configured".into(),
            ));
        }
        let needs_discovery = self
            .state
            .lock()
            .map_err(|_| BackendError::Rpc("state lock poisoned".into()))?
            .registry
            .get(service_id)
            .is_err();
        if needs_discovery {
            self.discover_service(json!({
                "serviceId": service_id,
                "artifactDigest": params.get("artifactDigest"),
            }))?;
        }
        {
            let state = self
                .state
                .lock()
                .map_err(|_| BackendError::Rpc("state lock poisoned".into()))?;
            let record = state.registry.get(service_id)?;
            if record.code_hash != service_code_hash {
                return Err(BackendError::CodeHashMismatch);
            }
        }
        let action = BASE64
            .decode(required_str(&params, "payloadBase64")?)
            .map_err(|error| BackendError::Rpc(format!("invalid payloadBase64: {error}")))?;
        let logical_id = self
            .transactions
            .enqueue(service_id, action, params.clone())?;

        let transaction = self
            .transactions
            .transaction(&logical_id)
            .ok_or_else(|| BackendError::Rpc("transaction disappeared from coordinator".into()))?;
        Ok(json!({
            "transactionId": logical_id,
            "status": "queued",
            "packageHash": transaction.package_hash.map(|hash| hash_hex(&hash)),
            "itemIndex": Value::Null,
            "actionIndex": transaction.action_index,
        }))
    }

    fn authoritative_expected_nonces(
        &self,
        service_id: u32,
        network: &dyn BackendNetwork,
    ) -> Result<(BTreeMap<[u8; 32], u64>, u64), BackendError> {
        let senders = self.transactions.pending_senders(service_id);
        let context = network.finalized_context()?;
        let canonical_root = network
            .service_storage_at(
                &context,
                service_id,
                service_runtime_core::MANAGED_STATE_COMMITMENT_KEY_V1,
            )?
            .and_then(|bytes| service_runtime_core::ManagedStateCommitmentV1::decode(&bytes).ok())
            .map(|commitment| commitment.root)
            .unwrap_or(EMPTY_STATE_ROOT_V1);
        let state = self
            .state
            .lock()
            .map_err(|_| BackendError::Rpc("state lock poisoned".into()))?;
        let record = state.registry.get(service_id)?.clone();
        let root = state.current_root(service_id)?;
        if root != canonical_root {
            return Err(BackendError::StateNotMaterialized);
        }
        let mut expected = BTreeMap::new();
        for (sender, nonce_key) in senders {
            if expected.contains_key(&sender) {
                continue;
            }
            let value = state
                .provider
                .value_at(record.service_key, root, &nonce_key)
                .map_err(BackendError::Provider)?;
            let nonce = match value {
                None => 0,
                Some(bytes) if bytes.len() == 8 => {
                    let mut encoded = [0u8; 8];
                    encoded.copy_from_slice(&bytes);
                    u64::from_le_bytes(encoded)
                }
                Some(_) => {
                    return Err(BackendError::Rpc(
                        "managed-state nonce is not a fixed-width u64".into(),
                    ))
                }
            };
            expected.insert(sender, nonce);
        }
        Ok((expected, u64::from(context.slot)))
    }

    /// Reconcile coordinator batches from authoritative Backend/Formal state.
    /// This runs independently of browser transaction-status polling.
    fn reconcile_in_flight_batches(&self) -> Result<(), BackendError> {
        let (network, loader) = match (&self.network, &self.pvm_loader) {
            (Some(network), Some(loader)) => (Arc::clone(network), Arc::clone(loader)),
            _ => return Ok(()),
        };
        let snapshots = self.transactions.in_flight_batches();
        let mut first_error = None;
        for batch in snapshots {
            let Some(package_hash) = batch.package_hash else {
                // Submission is synchronous in the dispatcher. A None hash is
                // a short lived flushing state; never unlock it on age alone.
                continue;
            };
            let key = WorkKey {
                service_id: batch.service_id,
                package_hash,
            };
            let work_params = json!({
                "serviceId": batch.service_id,
                "packageHash": hash_hex(&package_hash),
            });
            let status_result = (|| {
                let mut state = self
                    .state
                    .lock()
                    .map_err(|_| BackendError::Rpc("state lock poisoned".into()))?;
                let was_finalized = state.is_finalized(key);
                let result = match BackendEngine::new(network.clone(), loader.clone())
                    .status(&mut state, work_params)
                {
                    Ok(result) => result,
                    // Propagation delay is not terminal. Keep the batch locked
                    // and retry on the next reconciliation interval.
                    Err(BackendError::WorkNotFound) => return Ok(None),
                    Err(error) => return Err(error),
                };
                let work_status = result
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if work_status == "failed" {
                    return Ok(Some((result, false, true)));
                }
                let finalized = state.is_finalized(key);
                if !was_finalized && finalized && self.database.is_none() {
                    if let Some(store) = &self.persistence {
                        let service_key = state.registry.resolve_key(batch.service_id)?;
                        store.persist_registry(&state.registry)?;
                        if let Some(output) = state.prediction(batch.service_id, package_hash) {
                            state.append_recovery(
                                store.recovery_path(),
                                &RecoveryEnvelopeV1 {
                                    service_id: batch.service_id,
                                    service_key,
                                    output: output.clone(),
                                },
                            )?;
                        }
                    }
                }
                Ok(Some((result, finalized, false)))
            })();

            match status_result {
                Ok(None) => {
                    if self
                        .transactions
                        .record_batch_status(&batch.batch_id, "work_not_found")
                    {
                        eprintln!("TX_BATCH_STATUS service_id={} batch_id={} package_hash={} status=work_not_found age_ms={}", batch.service_id, batch.batch_id, hash_hex(&package_hash), batch.age.as_millis());
                    }
                }
                Ok(Some((result, _finalized, true))) => {
                    let error = result
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("Formal reported terminal failure")
                        .to_owned();
                    self.transactions.fail_batch(&batch.batch_id, error);
                    eprintln!("TX_BATCH_FAILED service_id={} batch_id={} package_hash={} transaction_count={}", batch.service_id, batch.batch_id, hash_hex(&package_hash), batch.logical_transaction_ids.len());
                }
                Ok(Some((_result, true, false))) => {
                    self.transactions.mark_materialized(&batch.batch_id);
                    eprintln!("TX_BATCH_FINALIZED service_id={} batch_id={} package_hash={} transaction_count={}", batch.service_id, batch.batch_id, hash_hex(&package_hash), batch.logical_transaction_ids.len());
                }
                Ok(Some((_result, false, false))) => {
                    let work_status = _result
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown");
                    if self
                        .transactions
                        .record_batch_status(&batch.batch_id, work_status)
                    {
                        eprintln!("TX_BATCH_STATUS service_id={} batch_id={} package_hash={} status={work_status} age_ms={}", batch.service_id, batch.batch_id, hash_hex(&package_hash), batch.age.as_millis());
                    }
                }
                Err(error) => {
                    eprintln!("TX_BATCH_RECONCILIATION_RETRY service_id={} batch_id={} package_hash={} error={error}", batch.service_id, batch.batch_id, hash_hex(&package_hash));
                    first_error.get_or_insert(error);
                }
            }
        }
        if let Some(error) = first_error {
            Err(error)
        } else {
            Ok(())
        }
    }

    fn dispatch_ready_batches(&self) -> Result<(), BackendError> {
        // Formal validates the finalized context before it accepts a Work.
        // The chain can advance while the backend plans and preflights a batch,
        // so retry that explicit pre-acceptance rejection with a fresh context.
        // No Work exists when Formal returns StaleContext, making this retry
        // safe for the same signed actions and nonce reservations.
        const MAX_STALE_CONTEXT_RETRIES: usize = 3;

        let (network, loader) = match (&self.network, &self.pvm_loader) {
            (Some(network), Some(loader)) => (Arc::clone(network), Arc::clone(loader)),
            _ => return Ok(()),
        };
        for service_id in self.transactions.queued_services() {
            if !self.transactions.is_batch_ready(service_id)? {
                continue;
            }
            let (expected_nonces, finalized_slot) =
                self.authoritative_expected_nonces(service_id, network.as_ref())?;
            let Some(batch) =
                self.transactions
                    .take_ready_batch(service_id, &expected_nonces, finalized_slot)?
            else {
                continue;
            };
            let batch_id = batch.batch_id.clone();
            let transaction_count = batch.actions.len();
            eprintln!("TX_BATCH_SELECTED service_id={service_id} batch_id={batch_id} transaction_count={transaction_count}");
            let mut submit_params = batch.params.clone();
            submit_params["extrinsicsBase64"] = Value::Array(
                batch
                    .extrinsics
                    .iter()
                    .cloned()
                    .map(Value::String)
                    .collect(),
            );
            let mut stale_context_retries = 0;
            let result = loop {
                let attempt_result = {
                    let mut state = self
                        .state
                        .lock()
                        .map_err(|_| BackendError::Rpc("state lock poisoned".into()))?;
                    BackendEngine::new(network.clone(), loader.clone()).submit_actions(
                        &mut state,
                        submit_params.clone(),
                        batch.actions.clone(),
                    )
                };
                match attempt_result {
                    Err(BackendError::StaleContext)
                        if stale_context_retries < MAX_STALE_CONTEXT_RETRIES =>
                    {
                        stale_context_retries += 1;
                        eprintln!(
                            "TX_BATCH_RETRY service_id={service_id} batch_id={batch_id} reason=StaleContext attempt={stale_context_retries} max_retries={MAX_STALE_CONTEXT_RETRIES}"
                        );
                    }
                    result => break result,
                }
            };
            match result {
                Ok((response, prediction)) => {
                    let package_hash = response
                        .get("packageHash")
                        .and_then(Value::as_str)
                        .map(parse_hash)
                        .transpose();
                    match package_hash {
                        Ok(Some(package_hash)) => {
                            self.transactions
                                .finish_batch(&batch_id, package_hash, prediction);
                            eprintln!("TX_BATCH_SUBMITTED service_id={service_id} batch_id={batch_id} package_hash={}", hash_hex(&package_hash));
                        }
                        Ok(None) => {
                            let error = "Formal may have accepted the Work but omitted packageHash";
                            self.transactions
                                .mark_batch_submission_unknown(&batch_id, error.into());
                            eprintln!("TX_BATCH_SUBMISSION_UNKNOWN service_id={service_id} batch_id={batch_id} transaction_count={transaction_count} error={error}");
                        }
                        Err(error) => {
                            self.transactions.mark_batch_submission_unknown(
                                &batch_id,
                                format!("Formal may have accepted the Work but returned an invalid packageHash: {error}"),
                            );
                            eprintln!("TX_BATCH_SUBMISSION_UNKNOWN service_id={service_id} batch_id={batch_id} transaction_count={transaction_count} error=invalid packageHash");
                        }
                    }
                }
                Err(BackendError::StaleContext) => {
                    self.transactions
                        .fail_batch(&batch_id, "STALE_CONTEXT".into());
                    eprintln!("TX_BATCH_FAILED service_id={service_id} batch_id={batch_id} transaction_count={transaction_count} error=STALE_CONTEXT");
                }
                Err(BackendError::NotSubmitted(error)) => {
                    self.transactions.fail_batch(&batch_id, error.clone());
                    eprintln!("TX_BATCH_FAILED service_id={service_id} batch_id={batch_id} transaction_count={transaction_count} error={error}");
                }
                Err(BackendError::NotSubmittedGuestFault(fault)) => {
                    let info = fault.json();
                    let code = info["code"]
                        .as_str()
                        .unwrap_or("GUEST_FAULT_UNKNOWN")
                        .to_owned();
                    let error = format!(
                        "{code}: {}",
                        info["message"].as_str().unwrap_or("guest execution failed")
                    );
                    self.transactions
                        .fail_batch_with_info(&batch_id, error.clone(), Some(info));
                    eprintln!("TX_BATCH_FAILED service_id={service_id} batch_id={batch_id} transaction_count={transaction_count} error_code={code}");
                }
                Err(BackendError::NotSubmittedPvmOutOfGas {
                    service_id: _,
                    code_hash,
                    stage,
                }) => {
                    let error = "PVM_OUT_OF_GAS: local guest preflight exceeded its gas budget";
                    let info = pvm_out_of_gas_info(Some(service_id), code_hash, stage);
                    self.transactions
                        .fail_batch_with_info(&batch_id, error.into(), Some(info));
                    eprintln!("TX_BATCH_FAILED service_id={service_id} batch_id={batch_id} transaction_count={transaction_count} error_code=PVM_OUT_OF_GAS");
                }
                Err(BackendError::QueueFull { retry_after_ms }) => {
                    let error = format!("QUEUE_FULL: retry after {retry_after_ms} ms");
                    self.transactions.fail_batch(&batch_id, error.clone());
                    eprintln!("TX_BATCH_FAILED service_id={service_id} batch_id={batch_id} transaction_count={transaction_count} error={error}");
                }
                Err(error) => {
                    self.transactions.mark_batch_submission_unknown(
                        &batch_id,
                        format!("submission outcome unknown: {error}"),
                    );
                    eprintln!("TX_BATCH_SUBMISSION_UNKNOWN service_id={service_id} batch_id={batch_id} transaction_count={transaction_count} error={error}");
                }
            }
        }
        Ok(())
    }

    fn transaction_status(&self, params: Value) -> Result<Value, BackendError> {
        let logical_id = required_str(&params, "transactionId")?.to_owned();
        let transaction = self
            .transactions
            .transaction(&logical_id)
            .ok_or(BackendError::WorkNotFound)?;
        let error_info = transaction.error_info.clone();
        if transaction.submission_unknown {
            return Ok(json!({
                "transactionId": logical_id,
                "status": "submission_unknown",
                "packageHash": transaction.package_hash.map(|hash| hash_hex(&hash)),
                "itemIndex": Value::Null,
                "actionIndex": transaction.action_index,
                "executionReceipt": Value::Null,
                "error": transaction.error,
                "errorInfo": error_info,
            }));
        }
        if let Some(error) = transaction.error {
            return Ok(json!({
                "transactionId": logical_id,
                "status": "failed",
                "packageHash": transaction.package_hash.map(|hash| hash_hex(&hash)),
                "itemIndex": Value::Null,
                "actionIndex": transaction.action_index,
                "executionReceipt": Value::Null,
                "error": error,
                "errorInfo": error_info,
            }));
        }
        let Some(package_hash) = transaction.package_hash else {
            return Ok(json!({
                "transactionId": logical_id,
                "status": "queued",
                "packageHash": Value::Null,
                "itemIndex": Value::Null,
                "actionIndex": transaction.action_index,
                "executionReceipt": Value::Null,
                "error": Value::Null,
                "errorInfo": Value::Null,
            }));
        };
        let work_params = json!({
            "serviceId": transaction.service_id,
            "packageHash": hash_hex(&package_hash),
        });
        let result = if let (Some(network), Some(loader)) = (&self.network, &self.pvm_loader) {
            let mut state = self
                .state
                .lock()
                .map_err(|_| BackendError::Rpc("state lock poisoned".into()))?;
            let key = WorkKey {
                service_id: transaction.service_id,
                package_hash,
            };
            let was_finalized = state.is_finalized(key);
            let result = match BackendEngine::new(Arc::clone(network), Arc::clone(loader))
                .status(&mut state, work_params.clone())
            {
                Ok(result) => result,
                Err(BackendError::WorkNotFound) => {
                    return Ok(json!({
                        "transactionId": logical_id,
                        "status": "packaged",
                        "packageHash": hash_hex(&package_hash),
                        "itemIndex": Value::Null,
                        "actionIndex": transaction.action_index,
                        "executionReceipt": Value::Null,
                        "error": Value::Null,
                    }))
                }
                Err(error) => return Err(error),
            };
            if let Some(batch_id) = transaction.batch_id.as_deref() {
                self.transactions.emit_diagnostics(batch_id, package_hash);
                if state.is_finalized(key) {
                    self.transactions.mark_materialized(batch_id);
                }
            }
            if !was_finalized && state.is_finalized(key) && self.database.is_none() {
                if let Some(store) = &self.persistence {
                    let service_key = state.registry.resolve_key(transaction.service_id)?;
                    store.persist_registry(&state.registry)?;
                    if let Some(output) = state.prediction(transaction.service_id, package_hash) {
                        state.append_recovery(
                            store.recovery_path(),
                            &RecoveryEnvelopeV1 {
                                service_id: transaction.service_id,
                                service_key,
                                output: output.clone(),
                            },
                        )?;
                    }
                }
            }
            result
        } else {
            match self.work.work_status(work_params) {
                Ok(result) => result,
                Err(BackendError::WorkNotFound) => {
                    return Ok(json!({
                        "transactionId": logical_id,
                        "status": "packaged",
                        "packageHash": hash_hex(&package_hash),
                        "itemIndex": Value::Null,
                        "actionIndex": transaction.action_index,
                        "executionReceipt": Value::Null,
                        "error": Value::Null,
                    }))
                }
                Err(error) => return Err(error),
            }
        };
        let work_status = result
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let lifecycle_tracking_available = self.network.is_some() && self.pvm_loader.is_some();
        let finalized = lifecycle_tracking_available
            && result.get("actionReceipts").is_some_and(Value::is_array);
        let mut best_context = None;
        let mut best_included = finalized;
        let mut best_chain_unknown = !lifecycle_tracking_available;
        let mut reorged = false;
        if !finalized && (work_status == "imported" || transaction.best_included) {
            if let Some(network) = &self.network {
                let prediction = self
                    .state
                    .lock()
                    .map_err(|_| BackendError::Rpc("state lock poisoned".into()))?
                    .prediction(transaction.service_id, package_hash)
                    .cloned();
                if let Some(prediction) = prediction {
                    match network.best_context().and_then(|context| {
                        let committed = network
                            .service_storage_at(
                                &context,
                                transaction.service_id,
                                service_runtime_core::MANAGED_STATE_COMMITMENT_KEY_V1,
                            )?
                            .map(|bytes| {
                                service_runtime_core::ManagedStateCommitmentV1::decode(&bytes)
                                    .map(|commitment| commitment.root)
                                    .map_err(BackendError::Wire)
                            })
                            .transpose()?
                            .unwrap_or(EMPTY_STATE_ROOT_V1);
                        Ok((context, committed))
                    }) {
                        Ok((context, root)) if root == prediction.new_root => {
                            self.transactions.mark_best_included(&logical_id);
                            best_context = Some(context);
                            best_included = true;
                        }
                        Ok((_, root))
                            if transaction.best_included && root == prediction.parent_root =>
                        {
                            reorged = true;
                        }
                        Ok((_, root)) if root == prediction.parent_root => {}
                        Ok(_) => best_chain_unknown = true,
                        Err(_) => best_chain_unknown = true,
                    }
                } else {
                    best_chain_unknown = true;
                }
            } else {
                best_chain_unknown = true;
            }
        }
        let status = if reorged {
            "reorged"
        } else if best_included || finalized {
            "imported"
        } else {
            match work_status {
                "insufficient_workers" | "pending" => "packaged",
                "awaiting_candidate" => "refining",
                "voting" | "accepted" => "reported",
                "imported" if result.get("actionReceipts").is_some_and(Value::is_array) => {
                    "imported"
                }
                "imported" => "reported",
                "failed" => "failed",
                _ => "reported",
            }
        };
        let mut output = json!({
            "transactionId": logical_id,
            "status": status,
            "packageHash": hash_hex(&package_hash),
            "itemIndex": result.get("itemIndex").cloned().unwrap_or(Value::Null),
            "actionIndex": transaction.action_index.map_or(Value::Null, Value::from),
            "executionReceipt": result
                .get("executionReceipt")
                .cloned()
                .or_else(|| result.get("receipt").cloned())
                .unwrap_or(Value::Null),
            "error": if reorged {
                json!("TRANSACTION_REORGED")
            } else {
                result.get("error").cloned().unwrap_or(Value::Null)
            },
            "bestChainStatus": if best_included {
                "included"
            } else if best_chain_unknown {
                "unknown"
            } else {
                "not_included"
            },
            "finalized": finalized,
        });
        if let Some(context) = best_context {
            output["bestContext"] = json!({
                "blockHash": hash_hex(&context.block_hash),
                "blockNumber": context.block_number,
                "stateRoot": hash_hex(&context.state_root),
                "slot": context.slot,
                "contextType": "best",
            });
        }
        if let Some(receipts) = result.get("actionReceipts") {
            output["actionReceipts"] = receipts.clone();
        }
        Ok(output)
    }

    fn coordinator_status(&self, params: Value) -> Result<Value, BackendError> {
        let supplied_token = params.get("adminToken").and_then(Value::as_str);
        if self
            .admin_token
            .as_deref()
            .is_none_or(|token| supplied_token != Some(token))
        {
            return Err(BackendError::Rpc(
                "coordinator diagnostics require the backend control-plane token".into(),
            ));
        }
        let service_id = params
            .get("serviceId")
            .map(|value| {
                value
                    .as_u64()
                    .and_then(|value| u32::try_from(value).ok())
                    .ok_or_else(|| BackendError::Rpc("serviceId must be a u32".into()))
            })
            .transpose()?;
        let queued = self.transactions.queued_transactions(service_id);
        let in_flight = self
            .transactions
            .in_flight_batches()
            .into_iter()
            .filter(|batch| service_id.is_none_or(|filter| filter == batch.service_id))
            .collect::<Vec<_>>();
        let service_ids = service_id.map_or_else(
            || {
                queued
                    .iter()
                    .map(|item| item.service_id)
                    .chain(in_flight.iter().map(|batch| batch.service_id))
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect::<Vec<_>>()
            },
            |value| vec![value],
        );
        let queued_json = queued
            .iter()
            .map(|item| {
                json!({
                    "transactionId": item.transaction_id,
                    "serviceId": item.service_id,
                    "senderKeyHash": item.sender.map(|sender| hash_hex(&service_runtime_core::blake2_256(&sender))),
                    "nonce": item.nonce,
                    "validUntil": item.valid_until,
                    "arrivalSequence": item.arrival_sequence,
                    "ageMs": item.age.as_millis(),
                })
            })
            .collect::<Vec<_>>();
        let in_flight_json = in_flight
            .iter()
            .map(|batch| {
                json!({
                    "batchId": batch.batch_id,
                    "serviceId": batch.service_id,
                    "packageHash": batch.package_hash.map(|hash| hash_hex(&hash)),
                    "transactionIds": batch.logical_transaction_ids,
                    "materialized": batch.materialized,
                    "ageMs": batch.age.as_millis(),
                })
            })
            .collect::<Vec<_>>();
        let services = service_ids
            .into_iter()
            .map(|id| {
                let service_queued = queued.iter().filter(|item| item.service_id == id).count();
                let service_in_flight = in_flight.iter().find(|batch| batch.service_id == id);
                json!({
                    "serviceId": id,
                    "queuedCount": service_queued,
                    "oldestQueuedAgeMs": queued.iter().filter(|item| item.service_id == id).map(|item| item.age.as_millis()).max(),
                    "flushing": self.transactions.is_flushing(id),
                    "inFlight": service_in_flight.map(|batch| json!({
                        "batchId": batch.batch_id,
                        "packageHash": batch.package_hash.map(|hash| hash_hex(&hash)),
                        "transactionIds": batch.logical_transaction_ids,
                        "materialized": batch.materialized,
                        "ageMs": batch.age.as_millis(),
                    })),
                })
            })
            .collect::<Vec<_>>();
        Ok(json!({
            "services": services,
            "queued": queued_json,
            "inFlight": in_flight_json,
        }))
    }

    fn work_status(&self, params: Value) -> Result<Value, BackendError> {
        if let Some(service_id) = params.get("serviceId") {
            let service_id = service_id
                .as_u64()
                .and_then(|value| u32::try_from(value).ok())
                .ok_or_else(|| BackendError::Rpc("serviceId must be a u32".into()))?;
            self.state
                .lock()
                .map_err(|_| BackendError::Rpc("state lock poisoned".into()))?
                .registry
                .get(service_id)?;
        }
        if let (Some(network), Some(loader)) = (&self.network, &self.pvm_loader) {
            let mut state = self
                .state
                .lock()
                .map_err(|_| BackendError::Rpc("state lock poisoned".into()))?;
            let key = params
                .get("packageHash")
                .and_then(Value::as_str)
                .map(parse_hash)
                .transpose()?;
            let service_id = params
                .get("serviceId")
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok());
            let prediction = match (service_id, key) {
                (Some(service_id), Some(package_hash)) => state
                    .prediction(service_id, package_hash)
                    .cloned()
                    .map(|output| {
                        (
                            WorkKey {
                                service_id,
                                package_hash,
                            },
                            output,
                        )
                    }),
                _ => None,
            };
            let was_finalized = prediction
                .as_ref()
                .is_some_and(|(key, _)| state.is_finalized(*key));
            let result = BackendEngine::new(Arc::clone(network), Arc::clone(loader))
                .status(&mut state, params)?;
            if let Some((key, output)) = prediction {
                if !was_finalized && state.is_finalized(key) && self.database.is_none() {
                    if let Some(store) = &self.persistence {
                        let service_key = state.registry.resolve_key(key.service_id)?;
                        store.persist_registry(&state.registry)?;
                        state.append_recovery(
                            store.recovery_path(),
                            &RecoveryEnvelopeV1 {
                                service_id: key.service_id,
                                service_key,
                                output,
                            },
                        )?;
                    }
                }
            }
            return Ok(result);
        }
        self.work.work_status(params)
    }

    fn get_prediction(&self, params: Value) -> Result<Value, BackendError> {
        let service_id = required_u32(&params, "serviceId")?;
        let package_hash = parse_hash(required_str(&params, "packageHash")?)?;
        let state = self
            .state
            .lock()
            .map_err(|_| BackendError::Rpc("state lock poisoned".into()))?;
        let output = state
            .prediction(service_id, package_hash)
            .ok_or_else(|| BackendError::Rpc("prediction not found".into()))?;
        Ok(json!({
            "serviceId": service_id,
            "packageHash": hash_hex(&package_hash),
            "parentRoot": hash_hex(&output.parent_root),
            "newRoot": hash_hex(&output.new_root),
            "externalDependencies": output.external_dependencies.iter().map(|dependency| json!({
                "serviceId": dependency.service_id,
                "stateRoot": hash_hex(&dependency.state_root),
            })).collect::<Vec<_>>(),
            "validUntil": output.transition_valid_until,
        }))
    }
}

#[derive(serde::Deserialize)]
struct RpcRequest {
    id: Value,
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct CapabilitiesJson {
    protocol_version: u32,
    managed_state_version: u32,
    multi_service: bool,
    external_state_witness: bool,
    dynamic_pvm_services: bool,
    transaction_lifecycle_version: u32,
    best_chain_tracking: bool,
    strict_finalized_receipts: bool,
    durable_transaction_lookup: bool,
}

impl Default for CapabilitiesJson {
    fn default() -> Self {
        let capabilities = CapabilitiesV1::default();
        Self {
            protocol_version: capabilities.protocol_version,
            managed_state_version: capabilities.managed_state_version,
            multi_service: capabilities.multi_service,
            external_state_witness: capabilities.external_state_witness,
            dynamic_pvm_services: capabilities.dynamic_pvm_services,
            transaction_lifecycle_version: 1,
            best_chain_tracking: true,
            strict_finalized_receipts: true,
            durable_transaction_lookup: false,
        }
    }
}

impl From<CapabilitiesV1> for CapabilitiesJson {
    fn from(capabilities: CapabilitiesV1) -> Self {
        Self {
            protocol_version: capabilities.protocol_version,
            managed_state_version: capabilities.managed_state_version,
            multi_service: capabilities.multi_service,
            external_state_witness: capabilities.external_state_witness,
            dynamic_pvm_services: capabilities.dynamic_pvm_services,
            transaction_lifecycle_version: 1,
            best_chain_tracking: true,
            strict_finalized_receipts: true,
            durable_transaction_lookup: false,
        }
    }
}

/// Minimal single-endpoint HTTP daemon. A production deployment can put TLS
/// and authentication in front of this listener; the routing/state contract
/// remains the same.
pub struct BackendDaemon {
    bind: String,
    handler: Arc<BackendRpcHandler>,
    active_connections: Arc<AtomicUsize>,
    cors_origins: Option<Vec<String>>,
}

impl BackendDaemon {
    pub fn new(bind: impl Into<String>, handler: Arc<BackendRpcHandler>) -> Self {
        Self {
            bind: bind.into(),
            handler,
            active_connections: Arc::new(AtomicUsize::new(0)),
            cors_origins: None,
        }
    }

    pub fn with_cors_origins(mut self, origins: Vec<String>) -> Result<Self, BackendError> {
        if origins.is_empty() || origins.iter().any(|origin| origin.trim().is_empty()) {
            return Err(BackendError::Rpc(
                "CORS origins must contain at least one non-empty origin".into(),
            ));
        }
        self.cors_origins = Some(origins);
        Ok(self)
    }

    pub fn bind(&self) -> &str {
        &self.bind
    }

    pub fn serve(&self) -> Result<(), BackendError> {
        let listener =
            TcpListener::bind(&self.bind).map_err(|error| BackendError::Rpc(error.to_string()))?;
        let cors = match &self.cors_origins {
            Some(origins) => origins.clone(),
            None if listener
                .local_addr()
                .map_err(|error| BackendError::Rpc(error.to_string()))?
                .ip()
                .is_loopback() => vec!["*".into()],
            None => {
                return Err(BackendError::Rpc(
                    "non-loopback backend bind requires --cors-origin or JAMSCRIPT_BACKEND_CORS_ORIGINS"
                        .into(),
                ))
            }
        };
        let dispatcher = Arc::clone(&self.handler);
        std::thread::spawn(move || {
            let mut last_reconcile = Instant::now();
            let reconcile_interval = Duration::from_millis(
                env_u64(
                    "JAMSCRIPT_RECONCILE_INTERVAL_MS",
                    COORDINATOR_RECONCILE_INTERVAL.as_millis() as u64,
                )
                .max(100),
            );
            loop {
                if last_reconcile.elapsed() >= reconcile_interval {
                    last_reconcile = Instant::now();
                    if let Err(error) = dispatcher.reconcile_in_flight_batches() {
                        eprintln!("backend transaction reconciliation error: {error}");
                    }
                }
                if let Err(error) = dispatcher.dispatch_ready_batches() {
                    eprintln!("backend transaction dispatcher error: {error}");
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        for stream in listener.incoming() {
            match stream {
                Ok(stream) => {
                    if self
                        .active_connections
                        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |active| {
                            (active < 64).then_some(active + 1)
                        })
                        .is_err()
                    {
                        continue;
                    }
                    let handler = Arc::clone(&self.handler);
                    let active_connections = Arc::clone(&self.active_connections);
                    let cors = cors.clone();
                    std::thread::spawn(move || {
                        if let Err(error) = serve_connection(stream, &handler, &cors) {
                            eprintln!("backend HTTP connection error: {error}");
                        }
                        active_connections.fetch_sub(1, Ordering::AcqRel);
                    });
                }
                Err(error) => return Err(BackendError::Rpc(error.to_string())),
            }
        }
        Ok(())
    }
}

fn serve_connection(
    mut stream: TcpStream,
    handler: &BackendRpcHandler,
    cors: &[String],
) -> Result<(), BackendError> {
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .map_err(|error| BackendError::Rpc(error.to_string()))?;
    stream
        .set_write_timeout(Some(Duration::from_secs(30)))
        .map_err(|error| BackendError::Rpc(error.to_string()))?;
    let (method, path, body, request_origin) = read_http_request(&mut stream)?;
    let allowed_origin = request_origin
        .as_deref()
        .filter(|origin| {
            cors.iter()
                .any(|allowed| allowed == "*" || allowed == *origin)
        })
        .or_else(|| {
            cors.iter()
                .find(|allowed| allowed.as_str() == "*")
                .map(String::as_str)
        })
        .unwrap_or("");
    let (status, response) = if method == "OPTIONS" {
        ("204 No Content", Vec::new())
    } else if method == "GET" && (path == "/healthz" || path == "/health/ready") {
        ("200 OK", br#"{"status":"ready"}"#.to_vec())
    } else if method == "GET" && path == "/readinessz" {
        match handler.readiness() {
            Ok(()) => ("200 OK", br#"{"status":"ready"}"#.to_vec()),
            Err(error) => (
                "503 Service Unavailable",
                json!({"status":"not_ready","error":rpc_error(&error)})
                    .to_string()
                    .into_bytes(),
            ),
        }
    } else if method == "POST" && path == "/" {
        ("200 OK", handler.handle_json(&body))
    } else {
        ("404 Not Found", b"not found".to_vec())
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\naccess-control-allow-origin: {allowed_origin}\r\naccess-control-allow-methods: GET, POST, OPTIONS\r\naccess-control-allow-headers: content-type, authorization\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        response.len()
    )
    .and_then(|_| stream.write_all(&response))
    .map_err(|error| BackendError::Rpc(error.to_string()))
}

// This includes base64 JSON uploads. It is deliberately larger than the
// binary artifact bound so a valid maximum-sized PVM can still be uploaded.
const MAX_HTTP_BYTES: usize = 32 * 1024 * 1024;
const MAX_HTTP_HEADER_BYTES: usize = 64 * 1024;

fn read_http_request(
    stream: &mut TcpStream,
) -> Result<(String, String, Vec<u8>, Option<String>), BackendError> {
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 8192];
    let header_end;
    loop {
        let read = stream
            .read(&mut buffer)
            .map_err(|error| BackendError::Rpc(error.to_string()))?;
        if read == 0 {
            return Err(BackendError::Rpc("truncated HTTP request".into()));
        }
        bytes.extend_from_slice(&buffer[..read]);
        if bytes.len() > MAX_HTTP_BYTES {
            return Err(BackendError::Rpc("HTTP request too large".into()));
        }
        if let Some(index) = find_bytes(&bytes, b"\r\n\r\n") {
            header_end = index + 4;
            if header_end > MAX_HTTP_HEADER_BYTES {
                return Err(BackendError::Rpc("HTTP headers too large".into()));
            }
            break;
        }
    }
    let header = std::str::from_utf8(&bytes[..header_end])
        .map_err(|error| BackendError::Rpc(error.to_string()))?;
    let mut lines = header.split("\r\n");
    let request_line = lines
        .next()
        .ok_or_else(|| BackendError::Rpc("missing HTTP request line".into()))?;
    let mut request_parts = request_line.split_whitespace();
    let method = request_parts
        .next()
        .ok_or_else(|| BackendError::Rpc("missing HTTP method".into()))?
        .to_owned();
    let path = request_parts
        .next()
        .ok_or_else(|| BackendError::Rpc("missing HTTP path".into()))?
        .to_owned();
    let mut content_length = None;
    let mut origin = None;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(BackendError::Rpc("malformed HTTP header".into()));
        };
        if name.eq_ignore_ascii_case("content-length") {
            let parsed = value
                .trim()
                .parse::<usize>()
                .map_err(|_| BackendError::Rpc("invalid Content-Length".into()))?;
            if content_length.replace(parsed).is_some() {
                return Err(BackendError::Rpc("duplicate Content-Length".into()));
            }
        }
        if name.eq_ignore_ascii_case("origin") && origin.replace(value.trim().to_owned()).is_some()
        {
            return Err(BackendError::Rpc("duplicate Origin".into()));
        }
    }
    let length = content_length.unwrap_or(0);
    if length > MAX_HTTP_BYTES || header_end.checked_add(length).is_none() {
        return Err(BackendError::Rpc("HTTP request too large".into()));
    }
    while bytes.len() < header_end + length {
        let read = stream
            .read(&mut buffer)
            .map_err(|error| BackendError::Rpc(error.to_string()))?;
        if read == 0 {
            return Err(BackendError::Rpc("truncated HTTP body".into()));
        }
        bytes.extend_from_slice(&buffer[..read]);
    }
    Ok((
        method,
        path,
        bytes[header_end..header_end + length].to_vec(),
        origin,
    ))
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn service_json(record: &ServiceRecord) -> Result<Value, BackendError> {
    Ok(json!({
        "serviceId": record.service_id,
        "serviceKey": hash_hex(record.service_key.as_bytes()),
        "codeHash": hash_hex(&record.code_hash),
        "abiVersion": record.abi_version,
        "artifact": {
            "format": ArtifactFormat::WIRE_NAME,
            "digest": hash_hex(&record.application_artifact.digest),
        },
        "networkDomain": record.deployment.network_domain.map(|hash| hash_hex(&hash)),
    }))
}

fn parse_service_record(params: &Value) -> Result<ServiceRecord, BackendError> {
    let artifact = params
        .get("artifact")
        .or_else(|| params.get("plannerArtifact"));
    let digest = if let Some(value) = artifact
        .and_then(Value::as_object)
        .and_then(|object| object.get("digest"))
        .and_then(Value::as_str)
    {
        parse_hash(value)?
    } else if let Some(value) = params.get("plannerArtifactDigest").and_then(Value::as_str) {
        parse_hash(value)?
    } else {
        return Err(BackendError::Rpc(
            "plannerArtifact.digest is required".into(),
        ));
    };
    let format = artifact
        .and_then(Value::as_object)
        .and_then(|object| object.get("format"))
        .and_then(Value::as_str)
        .map(ArtifactFormat::parse)
        .transpose()?
        .unwrap_or(ArtifactFormat::JamScriptPvmV1);
    Ok(ServiceRecord {
        service_id: required_u32(params, "serviceId")?,
        service_key: ServiceKeyV1::new(parse_hash(required_str(params, "serviceKey")?)?),
        code_hash: parse_hash(required_str(params, "codeHash")?)?,
        abi_version: required_u32(params, "abiVersion")?,
        application_artifact: ApplicationArtifactRef { digest, format },
        deployment: DeploymentMetadata {
            manifest_digest: params
                .get("manifestDigest")
                .and_then(Value::as_str)
                .map(parse_hash)
                .transpose()?,
            registered_at: params.get("registeredAt").and_then(Value::as_u64),
            network_domain: params
                .get("networkDomain")
                .and_then(Value::as_str)
                .map(parse_hash)
                .transpose()?,
        },
    })
}

fn required_str<'a>(params: &'a Value, name: &str) -> Result<&'a str, BackendError> {
    params
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| BackendError::Rpc(format!("{name} is required")))
}

fn required_u32(params: &Value, name: &str) -> Result<u32, BackendError> {
    params
        .get(name)
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| BackendError::Rpc(format!("{name} must be a u32")))
}

fn env_usize(name: &str, default: usize) -> usize {
    env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn env_u64(name: &str, default: u64) -> u64 {
    env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn parse_hash(value: &str) -> Result<StateRoot, BackendError> {
    let value = value.strip_prefix("0x").unwrap_or(value);
    if value.len() != 64 {
        return Err(BackendError::Rpc(
            "expected a 32-byte hexadecimal value".into(),
        ));
    }
    let mut output = [0; 32];
    for (index, pair) in value.as_bytes().chunks_exact(2).enumerate() {
        output[index] = (nibble(pair[0])? << 4) | nibble(pair[1])?;
    }
    Ok(output)
}

fn decode_hex(value: &str) -> Result<Vec<u8>, BackendError> {
    let value = value.strip_prefix("0x").unwrap_or(value);
    if !value.len().is_multiple_of(2) {
        return Err(BackendError::Rpc("invalid hexadecimal byte string".into()));
    }
    value
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| Ok((nibble(pair[0])? << 4) | nibble(pair[1])?))
        .collect()
}

fn decode_minijam_state_value(bytes: &[u8]) -> Result<Vec<u8>, BackendError> {
    let mut input = bytes;
    let value = <MiniJamStateValue as ScaleDecode>::decode(&mut input)
        .map_err(|error| BackendError::Rpc(format!("invalid MiniJAM StateValue: {error}")))?;
    if !input.is_empty() {
        return Err(BackendError::Rpc(
            "trailing bytes after MiniJAM StateValue".into(),
        ));
    }
    Ok(value.into_inner())
}

fn encode_minijam_state_value(bytes: &[u8]) -> Result<Vec<u8>, BackendError> {
    let value: MiniJamStateValue = bytes
        .to_vec()
        .try_into()
        .map_err(|_| BackendError::Rpc("MiniJAM StateValue exceeds its bound".into()))?;
    Ok(ScaleEncode::encode(&value))
}

fn nibble(value: u8) -> Result<u8, BackendError> {
    match value {
        b'0'..=b'9' => Ok(value - b'0'),
        b'a'..=b'f' => Ok(value - b'a' + 10),
        b'A'..=b'F' => Ok(value - b'A' + 10),
        _ => Err(BackendError::Rpc("invalid hexadecimal value".into())),
    }
}

fn hash_hex(bytes: &[u8]) -> String {
    let mut value = String::from("0x");
    for byte in bytes {
        value.push_str(&format!("{byte:02x}"));
    }
    value
}

fn query_json(service_id: u32, response: &StateQueryResponseV1) -> Result<Value, BackendError> {
    Ok(json!({
        "serviceId": service_id,
        "stateRoot": hash_hex(&response.state_root),
        "keyBase64": BASE64.encode(&response.key),
        "valueBase64": response.value.as_ref().map(|value| BASE64.encode(value)),
        "proofBase64": response.proof.iter().map(|node| BASE64.encode(node)).collect::<Vec<_>>(),
    }))
}

fn rpc_error(error: &BackendError) -> Value {
    if let BackendError::QueueFull { retry_after_ms } = error {
        return json!({
            "code": -32044,
            "message": "QUEUE_FULL",
            "data": { "retryAfterMs": retry_after_ms },
        });
    }
    match error {
        BackendError::GuestFault(fault) => {
            let info = fault.json();
            return json!({
                "code": -32046,
                "message": info["code"],
                "data": info,
            });
        }
        BackendError::PvmOutOfGas {
            service_id,
            code_hash,
            stage,
        } => {
            let info = pvm_out_of_gas_info(*service_id, *code_hash, stage);
            return json!({"code": -32047, "message": "PVM_OUT_OF_GAS", "data": info});
        }
        BackendError::NotSubmittedGuestFault(fault) => {
            let fault = fault.json();
            return json!({
                "code": -32045,
                "message": format!("NOT_SUBMITTED: {}", fault["code"].as_str().unwrap_or("GUEST_FAULT_UNKNOWN")),
                "data": { "code": "NOT_SUBMITTED", "cause": fault },
            });
        }
        BackendError::NotSubmittedPvmOutOfGas {
            service_id,
            code_hash,
            stage,
        } => {
            let fault = pvm_out_of_gas_info(*service_id, *code_hash, stage);
            return json!({
                "code": -32045,
                "message": "NOT_SUBMITTED: PVM_OUT_OF_GAS",
                "data": { "code": "NOT_SUBMITTED", "cause": fault },
            });
        }
        _ => {}
    }
    let (code, message) = match error {
        BackendError::Rpc(message) => (-32000, message.clone()),
        BackendError::NotSubmitted(message) => (-32045, format!("NOT_SUBMITTED: {message}")),
        BackendError::Registry(_) => (-32011, "unknown or invalid Service".into()),
        BackendError::Provider(_) => (-32030, "STATE_ROOT_UNAVAILABLE".into()),
        BackendError::StateNotMaterialized => (
            -32031,
            "STATE_NOT_MATERIALIZED: finalized managed-state root is not materialized".into(),
        ),
        BackendError::ServiceCorrupt(service_id) => (
            -32032,
            format!("SERVICE_STATE_CORRUPT: Service {service_id} is isolated"),
        ),
        BackendError::DatabaseInUse(_) => {
            (-32033, "backend data directory is already in use".into())
        }
        BackendError::StaleContext => (-32010, "STALE_CONTEXT".into()),
        BackendError::BestContextUnavailable => (-32043, "BEST_CONTEXT_UNAVAILABLE".into()),
        BackendError::QueueFull { .. } => unreachable!("queue full is handled above"),
        BackendError::WrongNetwork => (
            -32003,
            "WrongNetwork: signed action network domain does not match the connected chain".into(),
        ),
        BackendError::PredictionStale => (
            -32042,
            "canonical managed-state root disagrees with the predicted transition".into(),
        ),
        BackendError::WorkNotFound => (-32013, "work not found".into()),
        _ => (-32030, format!("backend request failed: {error:?}")),
    };
    json!({"code": code, "message": message})
}

#[derive(Clone, Default)]
pub struct BackendState {
    pub registry: ServiceRegistry,
    pub applications: ApplicationRegistry,
    pub provider: FullStateProvider,
    pending: BTreeMap<WorkKey, RuntimeRefineOutputV1>,
    predictions: BTreeMap<WorkKey, RuntimeRefineOutputV1>,
    finalized: std::collections::BTreeSet<WorkKey>,
    head_sequences: BTreeMap<u32, u64>,
    finalized_contexts: BTreeMap<u32, FinalizedContextV1>,
    corrupt_services: std::collections::BTreeSet<u32>,
    database: Option<Arc<BackendDatabase>>,
}

impl BackendState {
    pub fn with_registry(registry: ServiceRegistry) -> Self {
        Self {
            registry,
            ..Self::default()
        }
    }

    pub fn from_database(database: Arc<BackendDatabase>) -> Result<Self, BackendError> {
        let (registry, mut corrupt_services) = database.load_registry()?;
        let mut state = Self {
            registry,
            database: Some(database.clone()),
            corrupt_services: std::mem::take(&mut corrupt_services),
            ..Self::default()
        };
        let records = state.registry.iter().cloned().collect::<Vec<_>>();
        for record in records {
            match database.load_service_snapshot(record.service_id, record.service_key) {
                Ok((sequence, _root, snapshot, context)) => {
                    state.provider.insert(record.service_key, snapshot);
                    state.head_sequences.insert(record.service_id, sequence);
                    if let Some(context) = context {
                        state.finalized_contexts.insert(record.service_id, context);
                    }
                }
                Err(BackendError::ServiceStateCorrupt(service_id)) => {
                    state.corrupt_services.insert(service_id);
                }
                Err(error) => return Err(error),
            }
        }
        Ok(state)
    }

    pub fn is_corrupt(&self, service_id: u32) -> bool {
        self.corrupt_services.contains(&service_id)
    }

    pub fn current_root(&self, service_id: u32) -> Result<StateRoot, BackendError> {
        if self.is_corrupt(service_id) {
            return Err(BackendError::ServiceCorrupt(service_id));
        }
        let service = self.registry.get(service_id)?;
        self.provider
            .materialized_root(service.service_key)
            .map_err(BackendError::Provider)
    }

    pub fn state_sequence(&self, service_id: u32) -> Result<u64, BackendError> {
        self.registry.get(service_id)?;
        Ok(self.head_sequences.get(&service_id).copied().unwrap_or(0))
    }

    pub fn persist_service(&self, record: &ServiceRecord) -> Result<(), BackendError> {
        if let Some(database) = &self.database {
            database.persist_service(record)?;
        }
        Ok(())
    }

    pub fn register(&mut self, record: ServiceRecord) -> Result<(), BackendError> {
        let service_id = record.service_id;
        let changed_artifact = self
            .registry
            .get(service_id)
            .map(|existing| existing.application_artifact != record.application_artifact)
            .unwrap_or(false);
        self.registry
            .register(record)
            .map_err(BackendError::Registry)?;
        if changed_artifact {
            self.applications.remove(service_id);
        }
        Ok(())
    }

    pub fn register_planner(
        &mut self,
        service_id: u32,
        planner: Arc<dyn ApplicationPlanner>,
    ) -> Result<(), BackendError> {
        let service = self.registry.get(service_id)?;
        self.applications.bind(service, planner)
    }

    pub fn plan(
        &self,
        service_id: u32,
        request: &PlannerRequest,
    ) -> Result<PlannerResult, BackendError> {
        self.applications
            .get(service_id)?
            .plan(request)
            .map_err(BackendError::Planner)
    }

    pub fn application(&self, service_id: u32) -> Result<RegisteredApplication<'_>, BackendError> {
        Ok(RegisteredApplication::new(
            self.applications.get(service_id)?.as_ref(),
        ))
    }

    pub fn track_prediction(
        &mut self,
        service_id: u32,
        package_hash: StateRoot,
        output: RuntimeRefineOutputV1,
    ) -> Result<WorkKey, BackendError> {
        self.registry.get(service_id)?;
        let key = WorkKey {
            service_id,
            package_hash,
        };
        self.finalized.remove(&key);
        self.pending.insert(key, output.clone());
        self.predictions.insert(key, output);
        Ok(key)
    }

    pub fn prediction(
        &self,
        service_id: u32,
        package_hash: StateRoot,
    ) -> Option<&RuntimeRefineOutputV1> {
        self.predictions.get(&WorkKey {
            service_id,
            package_hash,
        })
    }

    pub fn materialize_prediction_snapshot(
        &mut self,
        service_id: u32,
        root: StateRoot,
    ) -> Result<bool, BackendError> {
        let Some((service_key, output)) = self
            .predictions
            .iter()
            .find(|(key, output)| key.service_id == service_id && output.new_root == root)
            .map(|(_, output)| {
                (
                    self.registry
                        .get(service_id)
                        .map(|record| record.service_key),
                    output.clone(),
                )
            })
        else {
            return Ok(false);
        };
        let service_key = service_key?;
        if self.provider.contains_root(service_key, root) {
            return Ok(true);
        }
        let recovery = StateRecoveryV1::decode(&output.recovery_payload)
            .map_err(|_| BackendError::InvalidEnvelope)?;
        if recovery
            .commitment()
            .map_err(|_| BackendError::InvalidEnvelope)?
            != output.recovery_commitment
        {
            return Err(BackendError::InvalidEnvelope);
        }
        let parent = self
            .provider
            .open(service_key, output.parent_root)
            .map_err(BackendError::Provider)?;
        let snapshot = parent
            .apply_diff(&recovery.diff)
            .map_err(|_| BackendError::Provider(ProviderError::MalformedResponse))?;
        if snapshot.root() != output.new_root {
            return Err(BackendError::InvalidEnvelope);
        }
        self.provider.insert_snapshot(service_key, snapshot);
        Ok(true)
    }

    pub fn is_finalized(&self, key: WorkKey) -> bool {
        self.finalized.contains(&key)
    }

    pub fn materialize_if_canonical(
        &mut self,
        key: WorkKey,
        canonical_root: StateRoot,
    ) -> Result<bool, BackendError> {
        let Some(output) = self.pending.get(&key).cloned() else {
            return Ok(false);
        };
        if canonical_root != output.new_root {
            return Ok(false);
        }
        let record = self.registry.get(key.service_id)?;
        self.commit_recovery(record.service_id, record.service_key, &output)?;
        self.pending.remove(&key);
        self.finalized.insert(key);
        Ok(true)
    }

    pub fn apply_recovery(&mut self, envelope: RecoveryEnvelopeV1) -> Result<(), BackendError> {
        let record = self
            .registry
            .get(envelope.service_id)
            .map_err(|_| BackendError::UnknownService)?;
        if record.service_key != envelope.service_key {
            return Err(BackendError::ServiceKeyMismatch);
        }
        self.commit_recovery(record.service_id, record.service_key, &envelope.output)
    }

    fn commit_recovery(
        &mut self,
        service_id: u32,
        service_key: ServiceKeyV1,
        output: &RuntimeRefineOutputV1,
    ) -> Result<(), BackendError> {
        if self.is_corrupt(service_id) {
            return Err(BackendError::ServiceCorrupt(service_id));
        }
        let current_root = self
            .provider
            .materialized_root(service_key)
            .map_err(BackendError::Provider)?;
        if current_root != output.parent_root {
            return Err(BackendError::RecoveryNotCanonical);
        }
        let recovery = StateRecoveryV1::decode(&output.recovery_payload)
            .map_err(|_| BackendError::InvalidEnvelope)?;
        if recovery
            .commitment()
            .map_err(|_| BackendError::InvalidEnvelope)?
            != output.recovery_commitment
        {
            return Err(BackendError::InvalidEnvelope);
        }
        let current = self
            .provider
            .open(service_key, current_root)
            .map_err(BackendError::Provider)?;
        let next = current
            .apply_diff(&recovery.diff)
            .map_err(|_| BackendError::Provider(ProviderError::MalformedResponse))?;
        if next.root() != output.new_root {
            return Err(BackendError::InvalidEnvelope);
        }
        let sequence = self
            .head_sequences
            .get(&service_id)
            .copied()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or(BackendError::EntryTooLarge)?;
        if let Some(database) = &self.database {
            database.commit_transition(
                service_id,
                service_key,
                sequence,
                output,
                &recovery.diff,
                self.finalized_contexts.get(&service_id),
            )?;
        }
        self.provider.insert(service_key, next);
        self.head_sequences.insert(service_id, sequence);
        Ok(())
    }

    pub fn append_recovery(
        &self,
        path: &Path,
        envelope: &RecoveryEnvelopeV1,
    ) -> Result<(), BackendError> {
        let encoded = envelope.encode()?;
        let length = u32::try_from(encoded.len()).map_err(|_| BackendError::EntryTooLarge)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|_| BackendError::InvalidEnvelope)?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|_| BackendError::InvalidEnvelope)?;
        file.write_all(&length.to_le_bytes())
            .and_then(|_| file.write_all(&encoded))
            .and_then(|_| file.sync_data())
            .map_err(|_| BackendError::InvalidEnvelope)
    }

    pub fn replay_recovery_log(&mut self, path: &Path) -> Result<(), BackendError> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(_) => return Err(BackendError::InvalidEnvelope),
        };
        let mut offset = 0usize;
        while offset < bytes.len() {
            let length_bytes = bytes
                .get(offset..offset + 4)
                .ok_or(BackendError::TruncatedLog)?;
            let length = u32::from_le_bytes(
                length_bytes
                    .try_into()
                    .map_err(|_| BackendError::TruncatedLog)?,
            ) as usize;
            offset += 4;
            if length > MAX_RECOVERY_BYTES + 128 * 1024 {
                return Err(BackendError::EntryTooLarge);
            }
            let entry = bytes
                .get(offset..offset + length)
                .ok_or(BackendError::TruncatedLog)?;
            offset += length;
            let envelope = RecoveryEnvelopeV1::decode(entry)?;
            self.apply_recovery(envelope)?;
        }
        Ok(())
    }
}

struct EnvelopeReader<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> EnvelopeReader<'a> {
    fn take(&mut self, length: usize) -> Result<&'a [u8], BackendError> {
        let end = self
            .offset
            .checked_add(length)
            .ok_or(BackendError::InvalidEnvelope)?;
        let bytes = self
            .bytes
            .get(self.offset..end)
            .ok_or(BackendError::TruncatedLog)?;
        self.offset = end;
        Ok(bytes)
    }

    fn u8(&mut self) -> Result<u8, BackendError> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> Result<u32, BackendError> {
        Ok(u32::from_le_bytes(
            self.take(4)?
                .try_into()
                .map_err(|_| BackendError::InvalidEnvelope)?,
        ))
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], BackendError> {
        self.take(N)?
            .try_into()
            .map_err(|_| BackendError::InvalidEnvelope)
    }

    fn bytes(&mut self, maximum: usize) -> Result<Vec<u8>, BackendError> {
        let length = self.u32()? as usize;
        if length > maximum {
            return Err(BackendError::EntryTooLarge);
        }
        Ok(self.take(length)?.to_vec())
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.offset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jam_codec::Encode as JamEncode;
    use jamscript_deployment::DeploymentError;
    use parity_scale_codec::Encode as ScaleEncode;
    use service_runtime_core::{
        ActionReceiptV1, ActionStatusV1, StateChangeV1, StateDiffV1, EMPTY_STATE_ROOT_V1,
    };
    #[cfg(feature = "pvm-memory-tests")]
    use service_runtime_core::{ManagedStateWitnessV1, StateAccessPlanV1};
    use service_runtime_host::MaterializedServiceStateProvider;
    use service_runtime_state::FullState;
    use std::sync::Arc;

    #[test]
    fn guest_fault_rpc_data_preserves_diagnostics_and_no_submit_cause() {
        let context = GuestFaultContext {
            record: GuestFaultRecordV1 {
                code: GuestFaultCodeV1::HeapLimitExceeded as u32,
                stage: GuestFaultStageV1::Plan as u32,
                requested_bytes: 65_536,
                alignment: 16,
                heap_committed_bytes: 16 * 1024 * 1024,
                heap_max_bytes: 16 * 1024 * 1024,
                live_requested_bytes: 15 * 1024 * 1024,
                high_water_requested_bytes: 15 * 1024 * 1024,
                cumulative_requested_bytes: 32 * 1024 * 1024,
                ..GuestFaultRecordV1::EMPTY
            },
            service_id: Some(7),
            code_hash: [0xabu8; 32],
        };
        let rpc = rpc_error(&BackendError::NotSubmittedGuestFault(context));
        assert_eq!(rpc["data"]["code"], "NOT_SUBMITTED");
        assert_eq!(rpc["data"]["cause"]["code"], "GUEST_HEAP_LIMIT_EXCEEDED");
        assert_eq!(rpc["data"]["cause"]["stage"], "plan");
        assert_eq!(rpc["data"]["cause"]["serviceId"], 7);
        assert_eq!(rpc["data"]["cause"]["details"]["requestedBytes"], 65_536);
        assert_eq!(
            rpc["data"]["cause"]["details"]["heapMaxBytes"],
            16 * 1024 * 1024
        );
    }

    #[test]
    fn pvm_out_of_gas_reports_known_stage_and_local_budget() {
        let info = pvm_out_of_gas_info(Some(7), [0x11; 32], "refine");
        assert_eq!(info["code"], "PVM_OUT_OF_GAS");
        assert_eq!(info["stage"], "refine");
        assert_eq!(info["details"]["gasLimit"], PVM_PREFLIGHT_GAS_LIMIT);
    }

    #[test]
    #[cfg(feature = "pvm-memory-tests")]
    fn actual_pvm_guest_decodes_multiple_large_actions_and_diagnostics_preserve_results() {
        let application = test_pvm_application("JAMSCRIPT_GUEST_MEMORY_TEST_ARTIFACT");
        let input = large_action_plan_input(&[530_000, 200_000]);
        let plan_without_diagnostics = application
            .invoke_with_gas_diagnostics(
                "jamscript_plan_v1",
                &input,
                [0; 32],
                None,
                100_000_000,
                false,
            )
            .expect("PVM should decode two large actions above the legacy heap limit");
        let plan_with_diagnostics = application
            .invoke_with_gas_diagnostics(
                "jamscript_plan_v1",
                &input,
                [0; 32],
                None,
                100_000_000,
                true,
            )
            .expect("diagnostics must not make a successful plan invocation fail");
        assert_eq!(plan_with_diagnostics, plan_without_diagnostics);

        let refine_input = RuntimeRefineInputV1 {
            version: RuntimeRefineInputV1::VERSION,
            managed_state: ManagedStateWitnessV1 {
                version: ManagedStateWitnessV1::VERSION,
                parent_root: EMPTY_STATE_ROOT_V1,
                access_plan: StateAccessPlanV1::from_keys(Vec::<Vec<u8>>::new()).unwrap(),
                storage_proof: Vec::new(),
            },
            external_state: Vec::new(),
            actions: Vec::new(),
        }
        .encode()
        .unwrap();
        let refine_without_diagnostics = application
            .invoke_with_gas_diagnostics(
                "minijam_refine",
                &refine_input,
                [0; 32],
                None,
                100_000_000,
                false,
            )
            .expect("empty-action refine should return a normal PVM result");
        RuntimeRefineOutputV1::decode(&refine_without_diagnostics)
            .expect("unmodified PVM refine output");
        let refine_with_diagnostics = application
            .invoke_with_gas_diagnostics(
                "minijam_refine",
                &refine_input,
                [0; 32],
                None,
                100_000_000,
                true,
            )
            .expect("diagnostics must not make a successful refine invocation fail");
        assert_eq!(refine_with_diagnostics, refine_without_diagnostics);
    }

    #[test]
    #[cfg(feature = "pvm-memory-tests")]
    fn actual_pvm_guest_reports_heap_limit_for_an_oversized_request() {
        let application = test_pvm_application("JAMSCRIPT_GUEST_MEMORY_LIMIT_TEST_ARTIFACT");
        let input = large_action_plan_input(&[530_000]);
        let error = application
            .invoke_with_gas("jamscript_plan_v1", &input, [0; 32], None, 100_000_000)
            .unwrap_err();
        let BackendError::GuestFault(fault) = error else {
            panic!("expected a validated guest memory fault, received {error:?}");
        };
        assert_eq!(
            GuestFaultCodeV1::from_u32(fault.record.code),
            Some(GuestFaultCodeV1::HeapLimitExceeded)
        );
        assert_eq!(
            GuestFaultStageV1::from_u32(fault.record.stage),
            Some(GuestFaultStageV1::Plan)
        );
        assert_eq!(fault.record.heap_max_bytes, 512 * 1024);
        assert_eq!(fault.record.heap_committed_bytes, 512 * 1024);
        assert!(fault.record.requested_bytes >= 530_000);
    }

    #[cfg(feature = "pvm-memory-tests")]
    fn test_pvm_application(environment_variable: &str) -> PvmApplication {
        let artifact = std::env::var_os(environment_variable)
            .unwrap_or_else(|| panic!("set {environment_variable} to service.polkavm"));
        let bytes = fs::read(artifact).expect("read test PVM artifact");
        let digest = service_runtime_core::blake2_256(&bytes);
        PvmApplication {
            artifact_digest: digest,
            bytes: Arc::new(bytes),
            canonical_code_hash: digest,
        }
    }

    #[cfg(feature = "pvm-memory-tests")]
    fn large_action_plan_input(action_sizes: &[usize]) -> Vec<u8> {
        let input = RuntimeRefineInputV1 {
            version: RuntimeRefineInputV1::VERSION,
            managed_state: ManagedStateWitnessV1 {
                version: ManagedStateWitnessV1::VERSION,
                parent_root: EMPTY_STATE_ROOT_V1,
                access_plan: StateAccessPlanV1::from_keys(Vec::<Vec<u8>>::new()).unwrap(),
                storage_proof: Vec::new(),
            },
            external_state: Vec::new(),
            actions: action_sizes.iter().map(|size| vec![0; *size]).collect(),
        }
        .encode()
        .unwrap();
        assert!(
            input.len() < 1_048_576,
            "the test payload must fit the fixed input buffer"
        );
        input
    }

    #[derive(Clone)]
    struct SingleResponse(Value);

    impl JsonRpcTransport for SingleResponse {
        fn call(
            &self,
            _endpoint: &str,
            _method: &str,
            _params: Value,
            _timeout: Duration,
            _mutating: bool,
        ) -> Result<Value, DeploymentError> {
            Ok(self.0.clone())
        }
    }

    struct StandardBestContextTransport;

    impl JsonRpcTransport for StandardBestContextTransport {
        fn call(
            &self,
            _endpoint: &str,
            method: &str,
            params: Value,
            _timeout: Duration,
            _mutating: bool,
        ) -> Result<Value, DeploymentError> {
            match method {
                "chain_getBlockHash" => {
                    assert_eq!(params, json!([]));
                    Ok(Value::String(hash_hex(&[0x66; 32])))
                }
                "chain_getHeader" => {
                    assert_eq!(params, json!([hash_hex(&[0x66; 32])]));
                    Ok(json!({ "number": "0xb", "stateRoot": hash_hex(&[0x77; 32]) }))
                }
                _ => panic!("unexpected RPC method: {method}"),
            }
        }
    }

    #[test]
    fn best_context_uses_standard_substrate_chain_rpcs() {
        let gateway = MiniJamNetworkGateway::new(
            StandardBestContextTransport,
            "http://node.test",
            "http://formal.test",
        );

        let context = gateway.best_context().unwrap();

        assert_eq!(context.block_hash, [0x66; 32]);
        assert_eq!(context.block_number, 11);
        assert_eq!(context.state_root, [0x77; 32]);
        assert_eq!(context.slot, 11);
    }

    fn record(id: u32, key: u8) -> ServiceRecord {
        ServiceRecord {
            service_id: id,
            service_key: ServiceKeyV1::new([key; 32]),
            code_hash: [key + 1; 32],
            abi_version: 1,
            application_artifact: ApplicationArtifactRef {
                digest: [key + 2; 32],
                format: ArtifactFormat::JamScriptPvmV1,
            },
            deployment: DeploymentMetadata::default(),
        }
    }

    fn output() -> RuntimeRefineOutputV1 {
        RuntimeRefineOutputV1::from_diff(
            [1; 32],
            [2; 32],
            vec![ActionReceiptV1 {
                action_hash: [3; 32],
                status: ActionStatusV1::Applied,
                error_code: None,
            }],
            StateDiffV1::default(),
        )
        .unwrap()
    }

    fn pending(
        sender: Option<u8>,
        nonce: Option<u64>,
        arrival_sequence: u64,
        action: u8,
    ) -> PendingAction {
        PendingAction {
            logical_id: format!("tx-{arrival_sequence}"),
            action: vec![action],
            sender: sender.map(|value| [value; 32]),
            nonce,
            nonce_storage_key: sender.map(|value| jamscript_runtime_core::nonce_key(&[value; 32])),
            valid_until: None,
            arrival_sequence,
            enqueued_at: Instant::now(),
            params: json!({"extrinsicsBase64": []}),
            extrinsics: Vec::new(),
        }
    }

    #[test]
    fn scheduler_defers_future_nonce_without_head_of_line_blocking() {
        let alice = [1; 32];
        let bob = [2; 32];
        let carol = [3; 32];
        let pending = vec![
            pending(Some(1), Some(2), 0, 2),
            pending(Some(2), Some(0), 1, 20),
            pending(Some(1), Some(0), 2, 0),
            pending(Some(3), Some(0), 3, 30),
            pending(Some(1), Some(1), 4, 1),
        ];
        let expected = BTreeMap::from([(alice, 0), (bob, 0), (carol, 0)]);
        let selected = select_canonical_indices(&pending, &expected, 5);
        assert_eq!(selected.selected, vec![1, 2, 3, 4, 0]);
        assert!(selected.stale.is_empty());
    }

    #[test]
    fn scheduler_stale_nonce_does_not_block_other_signers() {
        let pending = vec![
            pending(Some(1), Some(0), 0, 10),
            pending(Some(2), Some(0), 1, 20),
        ];
        let expected = BTreeMap::from([([1; 32], 1), ([2; 32], 0)]);
        let selected = select_canonical_indices(&pending, &expected, 2);
        assert_eq!(selected.selected, vec![1]);
        assert_eq!(selected.stale, vec![0]);
    }

    #[test]
    fn scheduler_is_deterministic_for_repeated_runs() {
        let pending = vec![
            pending(Some(1), Some(2), 0, 2),
            pending(Some(2), Some(0), 1, 20),
            pending(Some(1), Some(0), 2, 0),
            pending(Some(3), Some(0), 3, 30),
            pending(Some(1), Some(1), 4, 1),
        ];
        let expected = BTreeMap::from([([1; 32], 0), ([2; 32], 0), ([3; 32], 0)]);
        let first = select_canonical_indices(&pending, &expected, 5);
        for _ in 0..100 {
            let repeated = select_canonical_indices(&pending, &expected, 5);
            assert_eq!(repeated.selected, first.selected);
            assert_eq!(repeated.stale, first.stale);
        }
    }

    #[test]
    fn future_only_queue_uses_slow_recheck_deadline() {
        let coordinator = TransactionCoordinator {
            state: Mutex::new(TransactionCoordinatorState::default()),
            wake: Condvar::new(),
            max_actions: 3,
            flush_delay: Duration::ZERO,
            max_queued_per_service: 1024,
            max_queued_per_sender: 64,
        };
        {
            let mut state = coordinator.state.lock().unwrap();
            state
                .queued
                .insert(7, vec![pending(Some(1), Some(2), 0, 2)]);
            state
                .flush_deadlines
                .insert(7, Instant::now() - Duration::from_secs(1));
        }
        assert!(coordinator
            .take_ready_batch(7, &BTreeMap::from([([1; 32], 0)]), 10)
            .unwrap()
            .is_none());
        assert!(!coordinator.is_batch_ready(7).unwrap());
        assert_eq!(coordinator.queued_transactions(Some(7)).len(), 1);
        let state = coordinator.state.lock().unwrap();
        assert!(state.flush_deadlines[&7] > Instant::now() + Duration::from_millis(900));
    }

    #[test]
    fn stale_nonce_is_failed_and_removed_before_batching() {
        let coordinator = TransactionCoordinator::new();
        let stale = pending(Some(1), Some(0), 0, 0x11);
        let transaction_id = stale.logical_id.clone();
        {
            let mut state = coordinator.state.lock().unwrap();
            state.transactions.insert(
                transaction_id.clone(),
                LogicalTransaction {
                    service_id: 7,
                    batch_id: None,
                    package_hash: None,
                    action_index: None,
                    error: None,
                    error_info: None,
                    submission_unknown: false,
                    best_included: false,
                },
            );
            state.queued.insert(7, vec![stale]);
            state
                .flush_deadlines
                .insert(7, Instant::now() - Duration::from_secs(1));
        }

        assert!(coordinator
            .take_ready_batch(7, &BTreeMap::from([([1; 32], 1)]), 10)
            .unwrap()
            .is_none());
        assert!(coordinator.queued_transactions(Some(7)).is_empty());
        assert!(coordinator
            .transaction(&transaction_id)
            .unwrap()
            .error
            .unwrap()
            .starts_with("STALE_NONCE:"));
    }

    #[test]
    fn expired_transaction_is_failed_and_removed_before_batching() {
        let coordinator = TransactionCoordinator::new();
        let mut expired = pending(Some(1), Some(0), 0, 0x11);
        expired.valid_until = Some(5);
        let transaction_id = expired.logical_id.clone();
        {
            let mut state = coordinator.state.lock().unwrap();
            state.transactions.insert(
                transaction_id.clone(),
                LogicalTransaction {
                    service_id: 7,
                    batch_id: None,
                    package_hash: None,
                    action_index: None,
                    error: None,
                    error_info: None,
                    submission_unknown: false,
                    best_included: false,
                },
            );
            state.queued.insert(7, vec![expired]);
            state
                .flush_deadlines
                .insert(7, Instant::now() - Duration::from_secs(1));
        }

        assert!(coordinator
            .take_ready_batch(7, &BTreeMap::from([([1; 32], 0)]), 6)
            .unwrap()
            .is_none());
        assert!(coordinator.queued_transactions(Some(7)).is_empty());
        assert!(coordinator
            .transaction(&transaction_id)
            .unwrap()
            .error
            .unwrap()
            .starts_with("EXPIRED_BEFORE_DISPATCH:"));
    }

    #[test]
    fn transaction_coordinator_limits_one_in_flight_batch() {
        let coordinator = TransactionCoordinator {
            state: Mutex::new(TransactionCoordinatorState::default()),
            wake: Condvar::new(),
            max_actions: 3,
            flush_delay: Duration::ZERO,
            max_queued_per_service: 1024,
            max_queued_per_sender: 64,
        };
        let params = json!({"extrinsicsBase64": []});
        let first = coordinator.enqueue(7, vec![1], params.clone()).unwrap();
        let second = coordinator.enqueue(7, vec![2], params.clone()).unwrap();
        let third = coordinator.enqueue(7, vec![3], params).unwrap();
        assert_ne!(first, second);
        assert_ne!(second, third);

        let batch = coordinator
            .take_ready_batch(7, &BTreeMap::new(), 10)
            .unwrap()
            .unwrap();
        assert_eq!(batch.actions, vec![vec![1], vec![2], vec![3]]);
        assert!(coordinator
            .take_ready_batch(7, &BTreeMap::new(), 10)
            .unwrap()
            .is_none());
        let mapped = coordinator.transaction(&second).unwrap();
        assert_eq!(mapped.batch_id, Some(batch.batch_id.clone()));
        assert_eq!(mapped.action_index, Some(1));

        coordinator.finish_batch(&batch.batch_id, [9; 32], output());
        assert_eq!(
            coordinator.transaction(&first).unwrap().package_hash,
            Some([9; 32])
        );
        assert!(coordinator
            .take_ready_batch(7, &BTreeMap::new(), 10)
            .unwrap()
            .is_none());
        coordinator.mark_materialized(&batch.batch_id);
        assert!(coordinator
            .take_ready_batch(7, &BTreeMap::new(), 10)
            .unwrap()
            .is_none());

        let fourth = coordinator.enqueue(7, vec![4], json!({})).unwrap();
        let next = coordinator
            .take_ready_batch(7, &BTreeMap::new(), 10)
            .unwrap();
        assert!(next.is_some());
        assert_eq!(
            coordinator.transaction(&fourth).unwrap().action_index,
            Some(0)
        );
    }

    #[test]
    fn transaction_coordinator_rejects_queue_overflow_with_retry_hint() {
        let coordinator = TransactionCoordinator {
            state: Mutex::new(TransactionCoordinatorState::default()),
            wake: Condvar::new(),
            max_actions: 1,
            flush_delay: Duration::from_millis(50),
            max_queued_per_service: 1,
            max_queued_per_sender: 1,
        };
        coordinator.enqueue(7, vec![1], json!({})).unwrap();
        let error = coordinator.enqueue(7, vec![2], json!({})).unwrap_err();
        assert_eq!(
            error,
            BackendError::QueueFull {
                retry_after_ms: 100
            }
        );
        let rpc = rpc_error(&error);
        assert_eq!(rpc["code"], -32044);
        assert_eq!(rpc["message"], "QUEUE_FULL");
        assert_eq!(rpc["data"]["retryAfterMs"], 100);
    }

    fn handler_with_in_flight_batch(
        work_status: &str,
    ) -> (BackendRpcHandler, tempfile::TempDir, String, String) {
        let package_hash = [0x91; 32];
        let (prediction, canonical_root) = output_with_receipts(vec![ActionReceiptV1 {
            action_hash: [0x92; 32],
            status: ActionStatusV1::Applied,
            error_code: None,
        }]);
        let directory = tempfile::tempdir().unwrap();
        let loader = Arc::new(PvmArtifactLoader::new(Arc::new(
            DiskArtifactStore::new(directory.path()).unwrap(),
        )));
        let network = WorkStatusNetwork {
            result: work_status_result(work_status),
            canonical_root: Some(canonical_root),
            best_root: None,
        };
        let handler = BackendRpcHandler::new(
            state_with_prediction(package_hash, prediction.clone()),
            Arc::new(UnconfiguredWorkGateway),
        )
        .with_network(Arc::new(network))
        .with_pvm_artifact_loader(loader);
        let first = handler
            .transactions
            .enqueue(10, vec![0x01], json!({}))
            .unwrap();
        handler
            .transactions
            .state
            .lock()
            .unwrap()
            .flush_deadlines
            .insert(10, Instant::now() - Duration::from_secs(1));
        let batch = handler
            .transactions
            .take_ready_batch(10, &BTreeMap::new(), 11)
            .unwrap()
            .unwrap();
        handler
            .transactions
            .finish_batch(&batch.batch_id, package_hash, prediction);
        let second = handler
            .transactions
            .enqueue(10, vec![0x02], json!({}))
            .unwrap();
        handler
            .transactions
            .state
            .lock()
            .unwrap()
            .flush_deadlines
            .insert(10, Instant::now() - Duration::from_secs(1));
        (handler, directory, first, second)
    }

    #[test]
    fn background_reconcile_releases_imported_batch_without_transaction_status_polling() {
        let (handler, _directory, first, second) = handler_with_in_flight_batch("imported");
        assert!(!handler.transactions.is_batch_ready(10).unwrap());

        handler.reconcile_in_flight_batches().unwrap();

        assert!(handler.transactions.in_flight_batches().is_empty());
        assert!(handler
            .transactions
            .transaction(&first)
            .unwrap()
            .error
            .is_none());
        let next = handler
            .transactions
            .take_ready_batch(10, &BTreeMap::new(), 12)
            .unwrap()
            .unwrap();
        assert_eq!(
            handler.transactions.transaction(&second).unwrap().batch_id,
            Some(next.batch_id)
        );
    }

    #[test]
    fn background_reconcile_releases_formal_failed_batch_without_status_polling() {
        let (handler, _directory, first, second) = handler_with_in_flight_batch("failed");
        handler.reconcile_in_flight_batches().unwrap();

        assert!(handler.transactions.in_flight_batches().is_empty());
        assert!(handler
            .transactions
            .transaction(&first)
            .unwrap()
            .error
            .is_some());
        let next = handler
            .transactions
            .take_ready_batch(10, &BTreeMap::new(), 12)
            .unwrap()
            .unwrap();
        assert_eq!(
            handler.transactions.transaction(&second).unwrap().batch_id,
            Some(next.batch_id)
        );
    }

    #[derive(Clone)]
    struct WorkStatusNetwork {
        result: Value,
        canonical_root: Option<StateRoot>,
        best_root: Option<StateRoot>,
    }

    impl BackendNetwork for WorkStatusNetwork {
        fn genesis_hash(&self) -> Result<StateRoot, BackendError> {
            Err(BackendError::Rpc("unused test method".into()))
        }

        fn finalized_context(&self) -> Result<FinalizedContextV1, BackendError> {
            Ok(FinalizedContextV1 {
                block_hash: [0x44; 32],
                block_number: 10,
                state_root: [0x55; 32],
                slot: 11,
            })
        }

        fn best_context(&self) -> Result<FinalizedContextV1, BackendError> {
            Ok(FinalizedContextV1 {
                block_hash: [0x66; 32],
                block_number: 11,
                state_root: [0x77; 32],
                slot: 12,
            })
        }

        fn service_info(
            &self,
            _context: &FinalizedContextV1,
            _service_id: u32,
        ) -> Result<Option<ChainServiceInfoV1>, BackendError> {
            Err(BackendError::Rpc("unused test method".into()))
        }

        fn service_storage_at(
            &self,
            context: &FinalizedContextV1,
            _service_id: u32,
            _key: &[u8],
        ) -> Result<Option<Vec<u8>>, BackendError> {
            let root = if context.block_hash == [0x66; 32] {
                self.best_root
            } else {
                self.canonical_root
            };
            Ok(root.map(|root| {
                service_runtime_core::ManagedStateCommitmentV1::new(root)
                    .encode()
                    .to_vec()
            }))
        }

        fn service_code(
            &self,
            _context: &FinalizedContextV1,
            _service_id: u32,
            _code_hash: StateRoot,
        ) -> Result<Option<Vec<u8>>, BackendError> {
            Err(BackendError::Rpc("unused test method".into()))
        }

        fn submit_work(&self, _params: Value) -> Result<Value, BackendError> {
            Err(BackendError::Rpc("unused test method".into()))
        }

        fn work_status(&self, _params: Value) -> Result<Value, BackendError> {
            Ok(self.result.clone())
        }
    }

    #[test]
    fn managed_state_cannot_label_an_unfinalized_context_as_finalized() {
        let record = record(10, 1);
        let mut state = BackendState::default();
        state.register(record.clone()).unwrap();
        state
            .provider
            .insert(record.service_key, FullState::empty());
        let handler = BackendRpcHandler::new(state, Arc::new(UnconfiguredWorkGateway))
            .with_network(Arc::new(WorkStatusNetwork {
                result: Value::Null,
                canonical_root: Some(EMPTY_STATE_ROOT_V1),
                best_root: Some(EMPTY_STATE_ROOT_V1),
            }));

        let error = handler
            .get_managed_state(json!({
                "serviceId": 10,
                "stateRoot": hash_hex(&EMPTY_STATE_ROOT_V1),
                "keyBase64": "",
                "context": {
                    "blockHash": hash_hex(&[0x66; 32]),
                    "blockNumber": 11,
                    "stateRoot": hash_hex(&[0x77; 32]),
                    "slot": 12,
                    "contextType": "finalized",
                }
            }))
            .unwrap_err();

        assert_eq!(error, BackendError::StaleContext);
    }

    struct ReportedWorkGateway(Value);

    impl BackendWorkGateway for ReportedWorkGateway {
        fn submit_work(&self, _params: Value) -> Result<Value, BackendError> {
            Err(BackendError::Rpc("unused test method".into()))
        }

        fn work_status(&self, _params: Value) -> Result<Value, BackendError> {
            Ok(self.0.clone())
        }
    }

    #[test]
    fn unverified_upstream_receipt_does_not_claim_finality_or_best_inclusion() {
        let service = record(10, 1);
        let mut state = BackendState::default();
        state.register(service).unwrap();
        let handler = BackendRpcHandler::new(
            state,
            Arc::new(ReportedWorkGateway(work_status_result("imported"))),
        );
        let transaction_id = handler
            .transactions
            .enqueue(10, vec![0x01], json!({}))
            .unwrap();
        {
            let mut manager = handler.transactions.state.lock().unwrap();
            let transaction = manager.transactions.get_mut(&transaction_id).unwrap();
            transaction.package_hash = Some([0x71; 32]);
            transaction.action_index = Some(0);
        }

        let status = handler
            .transaction_status(json!({"transactionId": transaction_id}))
            .unwrap();

        assert_eq!(status["finalized"], false);
        assert_eq!(status["bestChainStatus"], "unknown");
    }

    fn work_status_result(status: &str) -> Value {
        json!({
            "status": status,
            "actionReceipts": [{
                "actionHash": "0xprovider-value-must-not-escape",
                "status": "applied",
                "errorCode": 999
            }]
        })
    }

    fn status_params(package_hash: StateRoot) -> Value {
        json!({
            "serviceId": 10,
            "packageHash": hash_hex(&package_hash)
        })
    }

    fn output_with_receipts(receipts: Vec<ActionReceiptV1>) -> (RuntimeRefineOutputV1, StateRoot) {
        let diff = StateDiffV1 {
            changes: vec![StateChangeV1 {
                key: b"receipt-test".to_vec(),
                value: Some(b"canonical".to_vec()),
            }],
        };
        let new_root = FullState::empty().apply_diff(&diff).unwrap().root();
        let output =
            RuntimeRefineOutputV1::from_diff(EMPTY_STATE_ROOT_V1, new_root, receipts, diff)
                .unwrap();
        (output, new_root)
    }

    fn run_status(
        network: WorkStatusNetwork,
        state: &mut BackendState,
        params: Value,
    ) -> Result<Value, BackendError> {
        let artifacts = tempfile::tempdir().unwrap();
        let loader = Arc::new(PvmArtifactLoader::new(Arc::new(
            DiskArtifactStore::new(artifacts.path()).unwrap(),
        )));
        BackendEngine::new(Arc::new(network), loader).status(state, params)
    }

    fn state_with_prediction(
        package_hash: StateRoot,
        output: RuntimeRefineOutputV1,
    ) -> BackendState {
        let service = record(10, 1);
        let mut state = BackendState::default();
        state.register(service.clone()).unwrap();
        state
            .provider
            .insert(service.service_key, FullState::empty());
        state.track_prediction(10, package_hash, output).unwrap();
        state
    }

    #[test]
    fn pending_and_voting_work_never_expose_action_receipts() {
        let package_hash = [0x71; 32];
        let (output, canonical_root) = output_with_receipts(vec![ActionReceiptV1 {
            action_hash: [0x72; 32],
            status: ActionStatusV1::Applied,
            error_code: None,
        }]);

        for status in ["pending", "voting"] {
            let mut state = state_with_prediction(package_hash, output.clone());
            let result = run_status(
                WorkStatusNetwork {
                    result: work_status_result(status),
                    canonical_root: Some(canonical_root),
                    best_root: None,
                },
                &mut state,
                status_params(package_hash),
            )
            .unwrap();
            assert!(result.get("actionReceipts").is_none(), "status={status}");
        }
    }

    #[test]
    fn imported_canonical_prediction_exposes_canonical_action_receipts() {
        let package_hash = [0x81; 32];
        let receipts = vec![
            ActionReceiptV1 {
                action_hash: [0x11; 32],
                status: ActionStatusV1::Applied,
                error_code: None,
            },
            ActionReceiptV1 {
                action_hash: [0x22; 32],
                status: ActionStatusV1::Failed,
                error_code: Some(17),
            },
            ActionReceiptV1 {
                action_hash: [0x33; 32],
                status: ActionStatusV1::Rejected,
                error_code: Some(23),
            },
        ];
        let (output, canonical_root) = output_with_receipts(receipts);
        let mut state = state_with_prediction(package_hash, output);
        let result = run_status(
            WorkStatusNetwork {
                result: work_status_result("imported"),
                canonical_root: Some(canonical_root),
                best_root: None,
            },
            &mut state,
            status_params(package_hash),
        )
        .unwrap();

        assert_eq!(
            result["actionReceipts"],
            json!([
                {
                    "actionHash": hash_hex(&[0x11; 32]),
                    "status": "applied",
                    "errorCode": null
                },
                {
                    "actionHash": hash_hex(&[0x22; 32]),
                    "status": "failed",
                    "errorCode": 17
                },
                {
                    "actionHash": hash_hex(&[0x33; 32]),
                    "status": "rejected",
                    "errorCode": 23
                }
            ])
        );
    }

    #[test]
    fn transaction_status_distinguishes_best_inclusion_from_finality_and_reorg() {
        let package_hash = [0x84; 32];
        let (prediction, included_root) = output_with_receipts(vec![ActionReceiptV1 {
            action_hash: [0x85; 32],
            status: ActionStatusV1::Applied,
            error_code: None,
        }]);
        let directory = tempfile::tempdir().unwrap();
        let loader = Arc::new(PvmArtifactLoader::new(Arc::new(
            DiskArtifactStore::new(directory.path()).unwrap(),
        )));
        let make_handler = |best_root, was_best_included| {
            let mut state = state_with_prediction(package_hash, prediction.clone());
            let handler = BackendRpcHandler::new(
                std::mem::take(&mut state),
                Arc::new(UnconfiguredWorkGateway),
            )
            .with_network(Arc::new(WorkStatusNetwork {
                result: work_status_result("imported"),
                canonical_root: Some(EMPTY_STATE_ROOT_V1),
                best_root: Some(best_root),
            }))
            .with_pvm_artifact_loader(Arc::clone(&loader));
            let transaction_id = handler
                .transactions
                .enqueue(10, vec![0x01], json!({}))
                .unwrap();
            {
                let mut state = handler.transactions.state.lock().unwrap();
                let transaction = state.transactions.get_mut(&transaction_id).unwrap();
                transaction.batch_id = Some("best-status-test".into());
                transaction.package_hash = Some(package_hash);
                transaction.action_index = Some(0);
                transaction.best_included = was_best_included;
            }
            (handler, transaction_id)
        };

        let (handler, transaction_id) = make_handler(included_root, false);
        let included = handler
            .transaction_status(json!({"transactionId": transaction_id}))
            .unwrap();
        assert_eq!(included["status"], "imported");
        assert_eq!(included["bestChainStatus"], "included");
        assert_eq!(included["finalized"], false);
        assert_eq!(included["bestContext"]["contextType"], "best");
        assert!(included.get("actionReceipts").is_none());

        let (handler, transaction_id) = make_handler(EMPTY_STATE_ROOT_V1, true);
        let reorged = handler
            .transaction_status(json!({"transactionId": transaction_id}))
            .unwrap();
        assert_eq!(reorged["status"], "reorged");
        assert_eq!(reorged["error"], "TRANSACTION_REORGED");
    }

    #[test]
    fn unknown_submission_is_not_reported_failed_or_released_for_replacement() {
        let handler =
            BackendRpcHandler::new(BackendState::default(), Arc::new(UnconfiguredWorkGateway));
        let transaction_id = handler
            .transactions
            .enqueue(10, vec![0x01], json!({}))
            .unwrap();
        let batch_id = "unknown-submission-test".to_owned();
        {
            let mut state = handler.transactions.state.lock().unwrap();
            state.batches.insert(
                batch_id.clone(),
                InFlightBatch {
                    service_id: 10,
                    logical_transaction_ids: vec![transaction_id.clone()],
                    package_hash: None,
                    predicted_output: None,
                    materialized: false,
                    diagnostics_emitted: false,
                    created_at: Instant::now(),
                    last_status: None,
                },
            );
            state.in_flight.insert(10, batch_id.clone());
        }
        handler
            .transactions
            .mark_batch_submission_unknown(&batch_id, "upstream response was lost".into());

        let status = handler
            .transaction_status(json!({"transactionId": transaction_id}))
            .unwrap();
        assert_eq!(status["status"], "submission_unknown");
        assert_eq!(status["error"], "upstream response was lost");
        assert!(!handler.transactions.is_batch_ready(10).unwrap());
    }

    #[test]
    fn stale_prediction_never_exposes_action_receipts() {
        let package_hash = [0x91; 32];
        let (output, _canonical_root) = output_with_receipts(vec![ActionReceiptV1 {
            action_hash: [0x92; 32],
            status: ActionStatusV1::Failed,
            error_code: Some(31),
        }]);
        let mut state = state_with_prediction(package_hash, output);
        let result = run_status(
            WorkStatusNetwork {
                result: work_status_result("imported"),
                canonical_root: Some([0x93; 32]),
                best_root: None,
            },
            &mut state,
            status_params(package_hash),
        );

        assert_eq!(result, Err(BackendError::PredictionStale));
        assert!(!state.pending.contains_key(&WorkKey {
            service_id: 10,
            package_hash,
        }));
    }

    #[test]
    fn network_gateway_uses_official_state_and_jambda_codecs() {
        let service_info = JamEncode::encode(&(
            1u8,
            [0x11u8; 32],
            0u64,
            10u64,
            20u64,
            0u64,
            0u64,
            0u32,
            0u32,
            0u32,
            u32::MAX,
        ));
        let state_value: MiniJamStateValue = service_info.try_into().unwrap();
        let encoded = ScaleEncode::encode(&state_value);
        let gateway = MiniJamNetworkGateway::new(
            SingleResponse(Value::String(hash_hex(&encoded))),
            "http://node.test",
            "http://formal.test",
        );
        let context = FinalizedContextV1 {
            block_hash: [0; 32],
            block_number: 1,
            state_root: [1; 32],
            slot: 1,
        };

        assert_eq!(
            gateway.service_info(&context, 7).unwrap(),
            Some(ChainServiceInfoV1 {
                service_id: 7,
                code_hash: [0x11; 32],
            })
        );
    }

    #[test]
    fn public_service_storage_value_preserves_minijam_state_value_wire_format() {
        let raw = vec![1, 1, 0xaa, 0xbb];
        let encoded = encode_minijam_state_value(&raw).unwrap();
        let mut input = encoded.as_slice();
        let decoded = <MiniJamStateValue as ScaleDecode>::decode(&mut input).unwrap();
        assert!(input.is_empty());
        assert_eq!(decoded.into_inner(), raw);
    }

    struct TestPlanner(StateRoot, Vec<u8>);

    impl ApplicationPlanner for TestPlanner {
        fn artifact_digest(&self) -> StateRoot {
            self.0
        }

        fn plan(&self, _request: &PlannerRequest) -> Result<PlannerResult, PlannerError> {
            Ok(PlannerResult {
                local_access_keys: vec![self.1.clone()],
                external_access_keys: BTreeMap::new(),
            })
        }
    }

    struct TestLoader;

    impl ApplicationArtifactLoader for TestLoader {
        fn load(
            &self,
            artifact: &ApplicationArtifactRef,
        ) -> Result<Arc<dyn ApplicationPlanner>, PlannerError> {
            let key = if artifact.digest == [3; 32] {
                b"a".to_vec()
            } else {
                b"b".to_vec()
            };
            Ok(Arc::new(TestPlanner(artifact.digest, key)))
        }
    }

    #[test]
    fn registry_enforces_bijective_identity_but_allows_code_upgrade() {
        let mut registry = ServiceRegistry::default();
        registry.register(record(10, 1)).unwrap();
        let mut upgraded = record(10, 1);
        upgraded.code_hash = [9; 32];
        registry.register(upgraded).unwrap();
        assert_eq!(registry.get(10).unwrap().code_hash, [9; 32]);
        assert_eq!(
            registry.register(record(10, 2)),
            Err(RegistryError::ServiceIdAlreadyBound)
        );
        assert_eq!(
            registry.register(record(11, 1)),
            Err(RegistryError::ServiceKeyAlreadyBound)
        );
    }

    #[test]
    fn same_package_hash_isolated_by_service_id() {
        let mut state = BackendState::default();
        state.register(record(10, 1)).unwrap();
        state.register(record(11, 2)).unwrap();
        let output = output();
        let package = [7; 32];
        assert_eq!(
            state
                .track_prediction(10, package, output.clone())
                .unwrap()
                .service_id,
            10
        );
        assert_eq!(
            state
                .track_prediction(11, package, output)
                .unwrap()
                .service_id,
            11
        );
        assert!(state.prediction(10, package).is_some());
        assert!(state.prediction(11, package).is_some());
    }

    #[test]
    fn one_backend_routes_distinct_planner_artifacts_without_rebuild() {
        let mut state = BackendState::default();
        state.register(record(10, 1)).unwrap();
        state.register(record(11, 2)).unwrap();
        let a_digest = state.registry.get(10).unwrap().application_artifact.digest;
        let b_digest = state.registry.get(11).unwrap().application_artifact.digest;
        state
            .register_planner(10, Arc::new(TestPlanner(a_digest, b"a".to_vec())))
            .unwrap();
        state
            .register_planner(11, Arc::new(TestPlanner(b_digest, b"b".to_vec())))
            .unwrap();
        assert_eq!(
            state
                .plan(10, &PlannerRequest { actions: vec![] })
                .unwrap()
                .local_access_keys,
            vec![b"a".to_vec()]
        );
        assert_eq!(
            state
                .plan(11, &PlannerRequest { actions: vec![] })
                .unwrap()
                .local_access_keys,
            vec![b"b".to_vec()]
        );
    }

    #[test]
    fn recovery_envelope_is_strict_and_service_scoped() {
        let envelope = RecoveryEnvelopeV1 {
            service_id: 10,
            service_key: ServiceKeyV1::new([1; 32]),
            output: output(),
        };
        let encoded = envelope.encode().unwrap();
        assert_eq!(RecoveryEnvelopeV1::decode(&encoded).unwrap(), envelope);
        assert!(matches!(
            RecoveryEnvelopeV1::decode(&encoded[..encoded.len() - 1]),
            Err(BackendError::TruncatedLog) | Err(BackendError::Wire(_))
        ));
        let mut trailing = encoded.clone();
        trailing.push(0);
        assert_eq!(
            RecoveryEnvelopeV1::decode(&trailing),
            Err(BackendError::InvalidEnvelope)
        );
    }

    #[test]
    fn disk_artifacts_are_content_addressed_and_fail_closed_on_corruption() {
        let directory = tempfile::tempdir().unwrap();
        let store = DiskArtifactStore::new(directory.path()).unwrap();
        let bytes = b"linked-pvm-artifact";
        let digest = service_runtime_core::blake2_256(bytes);
        assert_eq!(store.put_verified(digest, bytes).unwrap(), bytes.len());
        assert_eq!(store.put_verified(digest, bytes).unwrap(), bytes.len());
        assert_eq!(store.get_verified(digest).unwrap(), bytes);
        assert!(store.contains(digest).unwrap());
        assert_eq!(
            store.put_verified([9; 32], bytes),
            Err(BackendError::ArtifactDigestMismatch)
        );

        fs::write(store.path(&digest), b"corrupted").unwrap();
        assert_eq!(
            store.get_verified(digest),
            Err(BackendError::ArtifactCorrupt)
        );
        assert_eq!(store.contains(digest), Err(BackendError::ArtifactCorrupt));
    }

    #[test]
    fn public_rpc_exposes_capabilities_and_restricts_registration() {
        let handler =
            BackendRpcHandler::new(BackendState::default(), Arc::new(UnconfiguredWorkGateway))
                .with_admin_token("secret");
        let capabilities = handler
            .handle("jamscript_getCapabilitiesV1", Value::Null)
            .unwrap();
        assert_eq!(capabilities["protocolVersion"], 1);
        assert_eq!(capabilities["multiService"], true);
        assert_eq!(capabilities["transactionLifecycleVersion"], 1);
        assert_eq!(capabilities["bestChainTracking"], false);
        assert_eq!(capabilities["strictFinalizedReceipts"], false);
        assert_eq!(capabilities["durableTransactionLookup"], false);

        let (tracking_handler, _directory, _first, _second) =
            handler_with_in_flight_batch("accepted");
        let tracking_capabilities = tracking_handler
            .handle("jamscript_getCapabilitiesV1", Value::Null)
            .unwrap();
        assert_eq!(tracking_capabilities["bestChainTracking"], true);
        assert_eq!(tracking_capabilities["strictFinalizedReceipts"], true);

        let registration = json!({
            "serviceId": 10,
            "serviceKey": hash_hex([1; 32].as_slice()),
            "codeHash": hash_hex([2; 32].as_slice()),
            "abiVersion": 1,
            "plannerArtifact": {
                "digest": hash_hex([3; 32].as_slice()),
                "format": ArtifactFormat::WIRE_NAME
            }
        });
        assert!(handler
            .handle("jamscript_registerServiceV1", registration.clone())
            .is_err());
        let mut authorized = registration.as_object().unwrap().clone();
        authorized.insert("adminToken".into(), Value::String("secret".into()));
        handler
            .handle("jamscript_registerServiceV1", Value::Object(authorized))
            .unwrap();
        let services = handler
            .handle("jamscript_listServicesV1", Value::Null)
            .unwrap();
        assert_eq!(services.as_array().unwrap().len(), 1);
    }

    #[test]
    fn coordinator_diagnostics_requires_admin_token_and_omits_action_material() {
        let handler =
            BackendRpcHandler::new(BackendState::default(), Arc::new(UnconfiguredWorkGateway))
                .with_admin_token("secret");
        handler
            .transactions
            .enqueue(
                3083943385,
                vec![0xaa, 0xbb],
                json!({"payloadBase64": "private-action", "authorizationProof": "proof"}),
            )
            .unwrap();

        assert!(handler
            .handle(
                "jamscript_getCoordinatorStatusV1",
                json!({"serviceId": 3083943385u64})
            )
            .is_err());
        assert!(handler
            .handle(
                "jamscript_getCoordinatorStatusV1",
                json!({"serviceId": 3083943385u64, "adminToken": "wrong"}),
            )
            .is_err());
        let result = handler
            .handle(
                "jamscript_getCoordinatorStatusV1",
                json!({"serviceId": 3083943385u64, "adminToken": "secret"}),
            )
            .unwrap();
        assert_eq!(result["queued"].as_array().unwrap().len(), 1);
        assert!(result["queued"][0]["transactionId"].as_str().is_some());
        assert_eq!(result["queued"][0]["senderKeyHash"], Value::Null);
        let encoded = result.to_string();
        assert!(!encoded.contains("private-action"));
        assert!(!encoded.contains("authorizationProof"));
        assert!(!encoded.contains("proof"));
        assert!(!encoded.contains("payloadBase64"));
    }

    #[test]
    fn json_rpc_handler_returns_protocol_errors_without_panicking() {
        let handler =
            BackendRpcHandler::new(BackendState::default(), Arc::new(UnconfiguredWorkGateway));
        let response = handler.handle_json(
            br#"{"jsonrpc":"2.0","id":7,"method":"jamscript_getCapabilitiesV1","params":{}}"#,
        );
        let response: Value = serde_json::from_slice(&response).unwrap();
        assert_eq!(response["id"], 7);
        assert_eq!(response["result"]["managedStateVersion"], 1);

        let invalid = handler.handle_json(b"not json");
        let invalid: Value = serde_json::from_slice(&invalid).unwrap();
        assert_eq!(invalid["error"]["code"], -32600);

        for method in [
            "minijam_submitTransactionV1",
            "minijam_getTransactionStatusV1",
        ] {
            assert_eq!(
                handler.handle(method, Value::Null),
                Err(BackendError::Rpc(format!("method not found: {method}")))
            );
        }
    }

    #[test]
    fn registration_loads_service_artifacts_into_one_runtime() {
        let handler =
            BackendRpcHandler::new(BackendState::default(), Arc::new(UnconfiguredWorkGateway))
                .with_admin_token("secret")
                .with_artifact_loader(Arc::new(TestLoader));
        for (id, key) in [(10, 1), (11, 2)] {
            let record = record(id, key);
            let params = json!({
                "adminToken": "secret",
                "serviceId": record.service_id,
                "serviceKey": hash_hex(record.service_key.as_bytes()),
                "codeHash": hash_hex(&record.code_hash),
                "abiVersion": record.abi_version,
                "plannerArtifact": {
                    "digest": hash_hex(&record.application_artifact.digest),
                    "format": ArtifactFormat::WIRE_NAME,
                }
            });
            handler
                .handle("jamscript_registerServiceV1", params)
                .unwrap();
        }
        let state = handler.state.lock().unwrap();
        assert_eq!(
            state
                .plan(10, &PlannerRequest { actions: vec![] })
                .unwrap()
                .local_access_keys,
            vec![b"a".to_vec()]
        );
        assert_eq!(
            state
                .plan(11, &PlannerRequest { actions: vec![] })
                .unwrap()
                .local_access_keys,
            vec![b"b".to_vec()]
        );
    }

    #[test]
    fn recovery_log_replays_isolated_service_snapshots_after_restart() {
        let service_a = record(10, 1);
        let service_b = record(11, 2);
        let diff_a = StateDiffV1 {
            changes: vec![StateChangeV1 {
                key: b"a".to_vec(),
                value: Some(b"A".to_vec()),
            }],
        };
        let diff_b = StateDiffV1 {
            changes: vec![StateChangeV1 {
                key: b"b".to_vec(),
                value: Some(b"B".to_vec()),
            }],
        };
        let root_a = FullState::empty().apply_diff(&diff_a).unwrap().root();
        let root_b = FullState::empty().apply_diff(&diff_b).unwrap().root();
        let output_a = RuntimeRefineOutputV1::from_diff(
            service_runtime_core::EMPTY_STATE_ROOT_V1,
            root_a,
            Vec::new(),
            diff_a,
        )
        .unwrap();
        let output_b = RuntimeRefineOutputV1::from_diff(
            service_runtime_core::EMPTY_STATE_ROOT_V1,
            root_b,
            Vec::new(),
            diff_b,
        )
        .unwrap();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("recovery.log");
        let mut state = BackendState::default();
        state.register(service_a.clone()).unwrap();
        state.register(service_b.clone()).unwrap();
        state
            .append_recovery(
                &path,
                &RecoveryEnvelopeV1 {
                    service_id: service_a.service_id,
                    service_key: service_a.service_key,
                    output: output_a,
                },
            )
            .unwrap();
        state
            .append_recovery(
                &path,
                &RecoveryEnvelopeV1 {
                    service_id: service_b.service_id,
                    service_key: service_b.service_key,
                    output: output_b,
                },
            )
            .unwrap();

        let mut restarted = BackendState::default();
        restarted.register(service_a.clone()).unwrap();
        restarted.register(service_b.clone()).unwrap();
        restarted.replay_recovery_log(&path).unwrap();
        assert_eq!(
            restarted
                .provider
                .materialized_root(service_a.service_key)
                .unwrap(),
            root_a
        );
        assert_eq!(
            restarted
                .provider
                .materialized_root(service_b.service_key)
                .unwrap(),
            root_b
        );
    }

    #[test]
    fn rocksdb_restarts_with_independent_service_heads_and_state() {
        let directory = tempfile::tempdir().unwrap();
        let db_root = directory.path().join("db");
        let genesis = [0xabu8; 32];
        let database = Arc::new(BackendDatabase::open(&db_root, genesis).unwrap());
        let service_a = record(10, 1);
        let service_b = record(11, 2);
        let mut state = BackendState::from_database(database.clone()).unwrap();
        state.register(service_a.clone()).unwrap();
        state.register(service_b.clone()).unwrap();
        state.persist_service(&service_a).unwrap();
        state.persist_service(&service_b).unwrap();

        let diff_a = StateDiffV1 {
            changes: vec![StateChangeV1 {
                key: b"a".to_vec(),
                value: Some(b"A".to_vec()),
            }],
        };
        let diff_b = StateDiffV1 {
            changes: vec![StateChangeV1 {
                key: b"b".to_vec(),
                value: Some(b"B".to_vec()),
            }],
        };
        let root_a = FullState::empty().apply_diff(&diff_a).unwrap().root();
        let root_b = FullState::empty().apply_diff(&diff_b).unwrap().root();
        let output_a =
            RuntimeRefineOutputV1::from_diff(EMPTY_STATE_ROOT_V1, root_a, Vec::new(), diff_a)
                .unwrap();
        let output_b =
            RuntimeRefineOutputV1::from_diff(EMPTY_STATE_ROOT_V1, root_b, Vec::new(), diff_b)
                .unwrap();
        state
            .apply_recovery(RecoveryEnvelopeV1 {
                service_id: service_a.service_id,
                service_key: service_a.service_key,
                output: output_a,
            })
            .unwrap();
        state
            .apply_recovery(RecoveryEnvelopeV1 {
                service_id: service_b.service_id,
                service_key: service_b.service_key,
                output: output_b,
            })
            .unwrap();
        assert_eq!(state.current_root(10).unwrap(), root_a);
        assert_eq!(state.current_root(11).unwrap(), root_b);
        drop(state);
        drop(database);

        let database = Arc::new(BackendDatabase::open(&db_root, genesis).unwrap());
        let restarted = BackendState::from_database(database).unwrap();
        assert_eq!(restarted.current_root(10).unwrap(), root_a);
        assert_eq!(restarted.current_root(11).unwrap(), root_b);
        assert_eq!(restarted.state_sequence(10).unwrap(), 1);
        assert_eq!(restarted.state_sequence(11).unwrap(), 1);
        assert_eq!(
            restarted
                .provider
                .value_at(service_a.service_key, root_a, b"a")
                .unwrap(),
            Some(b"A".to_vec())
        );
        assert_eq!(
            restarted
                .provider
                .value_at(service_b.service_key, root_b, b"a")
                .unwrap(),
            None
        );
    }

    #[test]
    fn rocksdb_schema_and_genesis_are_startup_bindings() {
        let directory = tempfile::tempdir().unwrap();
        let db_root = directory.path().join("db");
        let database = BackendDatabase::open(&db_root, [1; 32]).unwrap();
        drop(database);
        assert!(matches!(
            BackendDatabase::open(&db_root, [2; 32]),
            Err(BackendError::GenesisMismatch)
        ));
    }

    #[test]
    fn proofless_state_rpc_returns_no_proof_and_reports_status() {
        let service = record(10, 1);
        let mut state = BackendState::default();
        state.register(service.clone()).unwrap();
        let snapshot = FullState::from_pairs([(b"key".as_slice(), b"value".as_slice())]).unwrap();
        let root = state.provider.insert(service.service_key, snapshot);
        let handler = BackendRpcHandler::new(state, Arc::new(UnconfiguredWorkGateway));
        let response = handler
            .handle(
                "jamscript_getStateV1",
                json!({
                    "serviceId": 10,
                    "keyBase64": BASE64.encode(b"key"),
                }),
            )
            .unwrap();
        assert_eq!(response["stateRoot"], hash_hex(&root));
        assert_eq!(response["valueBase64"], BASE64.encode(b"value"));
        assert!(response.get("proofBase64").is_none());
        let status = handler
            .handle(
                "jamscript_getServiceStateStatusV1",
                json!({"serviceId": 10}),
            )
            .unwrap();
        assert_eq!(status["status"], "ready");
        assert_eq!(status["materialized"], true);
    }

    #[test]
    fn http_daemon_supports_cors_preflight_and_json_rpc_origin() {
        fn request(handler: Arc<BackendRpcHandler>, request: String) -> String {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let thread = std::thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                serve_connection(stream, &handler, &["https://app.example".into()]).unwrap();
            });
            let mut stream = TcpStream::connect(address).unwrap();
            stream.write_all(request.as_bytes()).unwrap();
            let mut response = Vec::new();
            stream.read_to_end(&mut response).unwrap();
            thread.join().unwrap();
            String::from_utf8(response).unwrap()
        }

        let handler = Arc::new(BackendRpcHandler::new(
            BackendState::default(),
            Arc::new(UnconfiguredWorkGateway),
        ));
        let preflight = request(
            Arc::clone(&handler),
            "OPTIONS / HTTP/1.1\r\nOrigin: https://app.example\r\n\r\n".into(),
        );
        assert!(preflight.starts_with("HTTP/1.1 204 No Content"));
        assert!(preflight.contains("access-control-allow-origin: https://app.example"));
        assert!(preflight.contains("access-control-allow-methods: GET, POST, OPTIONS"));
        let body = r#"{"jsonrpc":"2.0","id":1,"method":"jamscript_getCapabilitiesV1","params":{}}"#;
        let rpc = request(
            handler,
            format!(
                "POST / HTTP/1.1\r\nOrigin: https://app.example\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            ),
        );
        assert!(rpc.starts_with("HTTP/1.1 200 OK"));
        assert!(rpc.contains("access-control-allow-origin: https://app.example"));
        assert!(rpc.contains("\"managedStateVersion\":1"));
    }
}
