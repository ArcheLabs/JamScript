use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use jamscript_codegen_rust::{
    generate_builder_application_rust, ArtifactBuildContext, ManagementPolicyConfig,
};
use jamscript_deployment::{
    load_service_artifact, redact_url, register_backend_service_with_network_domain,
    resolve_network, resolve_network_with_default_profile, validate_networks, CurlJsonRpcTransport,
    DeploymentConfig, DeploymentEngine, JsonRpcTransport, NetworkConfig, NetworkKind,
    NetworkOverrides, ResolvedNetwork,
};
use jamscript_ir::abi_for_language;
use jamscript_parser::{parse_service_v02, parse_service_v03};
use jamscript_target_jam::{verify_deployment_bundle, JamTarget, NativeModule};
use jamscript_toolchain::ToolchainManager;
use polkavm::{
    BackendKind, CallError as PvmCallError, Config as PvmConfig, Engine, GasMeteringKind, Linker,
    MemoryAccessError, Module, ModuleConfig, Reg,
};
use serde::Deserialize;
use service_runtime_core::{
    GuestFaultCodeV1, GuestFaultRecordV1, GuestFaultStageV1, GuestMemoryBudgetV1, ServiceKeyV1,
    GUEST_FAULT_RECORD_V1_LEN,
};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

#[derive(Parser)]
#[command(
    name = "jams",
    version = env!("JAMSCRIPT_RELEASE_VERSION"),
    about = "Deterministic TypeScript-like JAM Service toolchain"
)]
struct Cli {
    #[command(subcommand)]
    command: CommandKind,
}

#[derive(Subcommand)]
enum CommandKind {
    /// Local Jambda DevNode (source checkout).
    #[command(disable_help_flag = true)]
    Dev {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<std::ffi::OsString>,
    },
    /// Experimental native JAM service tooling (source checkout).
    #[command(disable_help_flag = true)]
    Native {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<std::ffi::OsString>,
    },
    New {
        name: String,
    },
    Check {
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    Abi {
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    Build {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long, default_value = "dist")]
        output: PathBuf,
        #[arg(long)]
        offline: bool,
    },
    Toolchain {
        #[command(subcommand)]
        command: ToolchainCommand,
    },
    Run {
        #[arg(default_value = "dist/service.pvm")]
        artifact: PathBuf,
        #[arg(long, default_value = "minijam_refine")]
        export: String,
        #[arg(long)]
        result: Option<PathBuf>,
    },
    Inspect {
        #[arg(default_value = "dist")]
        bundle: PathBuf,
    },
    Deploy {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        network: Option<String>,
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        deployment_rpc: Option<String>,
        #[arg(long)]
        node_rpc: Option<String>,
        #[arg(long)]
        backend_rpc: Option<String>,
        #[arg(long, default_value = "dist")]
        artifact: PathBuf,
        #[arg(long, default_value = "180s")]
        timeout: String,
        #[arg(long)]
        json: bool,
    },
    Network {
        #[command(subcommand)]
        command: NetworkCommand,
    },
    Backend {
        #[command(subcommand)]
        command: BackendCommand,
    },
}

#[derive(Subcommand)]
enum ToolchainCommand {
    Status {
        #[arg(long)]
        json: bool,
    },
    Install {
        #[arg(long)]
        archive: Option<PathBuf>,
    },
    Verify,
    Path,
}

#[derive(Subcommand)]
enum NetworkCommand {
    List {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
    Show {
        name: String,
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum BackendCommand {
    Start {
        #[arg(long, default_value = ".")]
        path: PathBuf,
        #[arg(long, help = "Network profile name (defaults to local)")]
        network: Option<String>,
        #[arg(long)]
        bind: Option<String>,
        #[arg(long)]
        data_dir: Option<PathBuf>,
        #[arg(long)]
        node_rpc: Option<String>,
        #[arg(long)]
        formal_rpc: Option<String>,
        #[arg(long = "cors-origin", action = clap::ArgAction::Append)]
        cors_origins: Vec<String>,
    },
}

struct DeployOptions {
    path: PathBuf,
    network: Option<String>,
    kind: Option<String>,
    deployment_rpc: Option<String>,
    node_rpc: Option<String>,
    backend_rpc: Option<String>,
    artifact: PathBuf,
    timeout: String,
    json: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    package: Package,
    compiler: Option<CompilerConfig>,
    guest: Option<GuestConfig>,
    native: Option<BTreeMap<String, NativeConfig>>,
    management: Option<ManagementConfig>,
    networks: Option<BTreeMap<String, NetworkConfig>>,
    deployment: Option<DeploymentConfig>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GuestConfig {
    memory: Option<GuestMemoryConfig>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GuestMemoryConfig {
    heap_initial_bytes: Option<u32>,
    heap_max_bytes: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CompilerConfig {
    backend: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServiceMetadata {
    version: u8,
    #[serde(rename = "serviceKey")]
    service_key: String,
    #[serde(rename = "instanceId")]
    instance_id: Option<String>,
    name: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagementConfig {
    #[serde(default = "default_management_mode")]
    mode: String,
    account: Option<String>,
}

fn default_management_mode() -> String {
    "deployer".into()
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Package {
    name: String,
    version: String,
    entry: String,
    language: String,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeConfig {
    language: String,
    sources: Vec<String>,
    #[serde(default)]
    include_dirs: Vec<String>,
}

fn devnode_command(executable: &Path) -> Result<std::process::Command> {
    let directory = executable
        .parent()
        .context("missing JamScript executable directory")?;
    let packaged = directory.join(concat!("jams-devnode-", env!("JAMSCRIPT_RELEASE_VERSION")));
    if packaged.is_file() {
        return Ok(std::process::Command::new(packaged));
    }

    let entry = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/jambda-probe/dev.py");
    if !entry.is_file() {
        bail!("DevNode runtime is not installed. Install a DevNode-enabled Linux x86-64 JamScript release");
    }
    let mut command = std::process::Command::new("python3");
    command.arg("-B").arg(entry);
    Ok(command)
}

fn main() -> Result<()> {
    match Cli::parse().command {
        CommandKind::Dev { args } => {
            let mut cmd = devnode_command(
                &std::env::current_exe().context("locating the JamScript executable")?,
            )?;
            cmd.args(args);
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                Err(cmd.exec()).context("starting local DevNode")
            }
            #[cfg(not(unix))]
            bail!("DevNode currently requires Unix")
        }
        CommandKind::Native { args } => {
            let entry = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/jam-native/cli.py");
            if !entry.is_file() {
                bail!("native commands require the original JamScript checkout");
            }
            let status = std::process::Command::new("python3")
                .arg(entry)
                .args(args)
                .status()
                .context("starting native JAM commands")?;
            if !status.success() {
                std::process::exit(status.code().unwrap_or(1))
            }
            Ok(())
        }
        CommandKind::New { name } => new_project(&name),
        CommandKind::Check { path } => {
            let (_, ir) = load(&path)?;
            let actions = ir
                .actions
                .iter()
                .map(|action| action.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            println!("checked {} actions [{}]", path.display(), actions);
            Ok(())
        }
        CommandKind::Abi { path } => {
            let (_manifest, ir) = load(&path)?;
            let abi = abi_for_language(&ir, &ir.language_version)?;
            println!("{}", serde_json::to_string_pretty(&abi)?);
            Ok(())
        }
        CommandKind::Build {
            path,
            output,
            offline,
        } => {
            if offline {
                std::env::set_var("JAMSCRIPT_OFFLINE", "1");
            }
            build(&path, &output)
        }
        CommandKind::Toolchain { command } => toolchain_command(command),
        CommandKind::Run {
            artifact,
            export,
            result,
        } => run_artifact(&artifact, &export, result.as_deref()),
        CommandKind::Inspect { bundle } => inspect(&bundle),
        CommandKind::Deploy {
            path,
            network,
            kind,
            deployment_rpc,
            node_rpc,
            backend_rpc,
            artifact,
            timeout,
            json,
        } => deploy(DeployOptions {
            path,
            network,
            kind,
            deployment_rpc,
            node_rpc,
            backend_rpc,
            artifact,
            timeout,
            json,
        }),
        CommandKind::Network { command } => network_command(command),
        CommandKind::Backend { command } => match command {
            BackendCommand::Start {
                path,
                network,
                bind,
                data_dir,
                node_rpc,
                formal_rpc,
                cors_origins,
            } => backend_start(BackendStartOptions {
                path,
                network,
                bind,
                data_dir,
                node_rpc,
                formal_rpc,
                cors_origins,
            }),
        },
    }
}

struct BackendStartOptions {
    path: PathBuf,
    network: Option<String>,
    bind: Option<String>,
    data_dir: Option<PathBuf>,
    node_rpc: Option<String>,
    formal_rpc: Option<String>,
    cors_origins: Vec<String>,
}

fn backend_start(options: BackendStartOptions) -> Result<()> {
    let BackendStartOptions {
        path,
        network,
        bind,
        data_dir,
        node_rpc,
        formal_rpc,
        cors_origins,
    } = options;
    let project_root = path
        .canonicalize()
        .with_context(|| format!("locating JamScript project {}", path.display()))?;
    let manifest = read_manifest(&project_root)?;
    let resolved = resolve_backend_network(&manifest, network, node_rpc, formal_rpc)?;
    let node_rpc = resolved
        .node_rpc
        .clone()
        .ok_or_else(|| anyhow::anyhow!("backend start requires node_rpc"))?;
    let formal_rpc = resolved.deployment_rpc.clone();
    verify_backend_genesis_pin(
        &CurlJsonRpcTransport,
        &node_rpc,
        resolved.genesis_hash.as_deref(),
    )?;
    let binary = find_backend_binary()?;
    let bind = bind.or_else(|| std::env::var("JAMSCRIPT_BACKEND_BIND").ok());
    let data_dir = data_dir.or_else(|| {
        std::env::var("JAMSCRIPT_BACKEND_DATA")
            .ok()
            .map(PathBuf::from)
    });
    let mut command = backend_command(
        &binary,
        &node_rpc,
        &formal_rpc,
        bind,
        data_dir,
        &cors_origins,
    );
    println!(
        "Starting JamScript backend in the foreground using network profile '{}'",
        resolved.display_name()
    );
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let error = command.exec();
        Err(anyhow::anyhow!(
            "starting backend {}: {error}",
            binary.display()
        ))
    }
    #[cfg(not(unix))]
    {
        let status = command
            .status()
            .with_context(|| format!("starting backend {}", binary.display()))?;
        if !status.success() {
            bail!("backend exited with {status}");
        }
        Ok(())
    }
}

fn resolve_backend_network(
    manifest: &Manifest,
    network: Option<String>,
    node_rpc: Option<String>,
    formal_rpc: Option<String>,
) -> Result<ResolvedNetwork> {
    let resolved = resolve_network_with_default_profile(
        manifest.networks.as_ref(),
        manifest.deployment.as_ref(),
        NetworkOverrides {
            network,
            node_rpc,
            deployment_rpc: formal_rpc,
            ..NetworkOverrides::default()
        },
        Some("local"),
    )
    .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    if resolved.kind != NetworkKind::MiniJam {
        bail!("backend start requires a network profile with kind = \"minijam\"");
    }
    Ok(resolved)
}

fn verify_backend_genesis_pin<T: JsonRpcTransport>(
    transport: &T,
    node_rpc: &str,
    expected: Option<&str>,
) -> Result<()> {
    let Some(expected) = expected else {
        return Ok(());
    };
    let actual = transport
        .call(
            node_rpc,
            "chain_getBlockHash",
            serde_json::json!([0]),
            std::time::Duration::from_secs(10),
            false,
        )
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    let actual = actual
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("node genesis RPC returned no hash"))?;
    if parse_hash(expected)? != parse_hash(actual)? {
        bail!("backend network genesis hash does not match jamscript.toml");
    }
    Ok(())
}

fn backend_command(
    binary: &Path,
    node_rpc: &str,
    formal_rpc: &str,
    bind: Option<String>,
    data_dir: Option<PathBuf>,
    cors_origins: &[String],
) -> std::process::Command {
    let mut command = std::process::Command::new(binary);
    command
        .arg("--node-rpc")
        .arg(node_rpc)
        .arg("--formal-rpc")
        .arg(formal_rpc);
    if let Some(bind) = bind {
        command.arg("--bind").arg(bind);
    }
    if let Some(data_dir) = data_dir {
        command.arg("--data-dir").arg(data_dir);
    }
    for origin in cors_origins {
        command.arg("--cors-origin").arg(origin);
    }
    command
}

fn find_backend_binary() -> Result<PathBuf> {
    if let Ok(current) = std::env::current_exe() {
        if let Some(candidate) = current
            .parent()
            .map(|path| path.join("jamscript-service-backend"))
        {
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        for directory in std::env::split_paths(&path) {
            let candidate = directory.join("jamscript-service-backend");
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    if let Some(path) = std::env::var_os("JAMSCRIPT_BACKEND_BIN") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Ok(path);
        }
        bail!(
            "JAMSCRIPT_BACKEND_BIN does not point to a file: {}",
            path.display()
        );
    }
    bail!("JamScript backend binary is not installed. Install the backend package or use Docker.")
}

fn toolchain_command(command: ToolchainCommand) -> Result<()> {
    let manager = ToolchainManager::new()?;
    match command {
        ToolchainCommand::Status { json } => {
            let status = manager.status();
            if json {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else {
                println!("Toolchain: {}", status.toolchain_id);
                println!("Platform: {}", status.platform);
                println!("Installed: {}", yes_no(status.installed));
                println!("Verified: {}", yes_no(status.verified));
                if let Some(error) = status.error {
                    println!("Status: {error}");
                }
            }
            Ok(())
        }
        ToolchainCommand::Install { archive } => {
            let toolchain = match archive {
                Some(archive) => manager.install_archive(&archive)?,
                None => manager.install()?,
            };
            println!("Toolchain verified at {}", toolchain.root.display());
            Ok(())
        }
        ToolchainCommand::Verify => {
            let toolchain = manager.verify()?;
            println!("Toolchain verified at {}", toolchain.root.display());
            Ok(())
        }
        ToolchainCommand::Path => {
            println!("{}", manager.path()?.display());
            Ok(())
        }
    }
}

fn run_artifact(artifact: &Path, export: &str, result_path: Option<&Path>) -> Result<()> {
    let bytes = fs::read(artifact)
        .with_context(|| format!("reading PVM artifact {}", artifact.display()))?;
    let mut config = PvmConfig::new();
    config.set_backend(Some(BackendKind::Interpreter));
    let engine = Engine::new(&config).context("creating PolkaVM interpreter")?;
    let mut module_config = ModuleConfig::new();
    module_config.set_gas_metering(Some(GasMeteringKind::Sync));
    let module =
        Module::new(&engine, &module_config, bytes.into()).context("loading PVM artifact")?;
    let payload = empty_refine_input();
    let mut linker: Linker<(), MemoryAccessError> = Linker::new();
    linker
        .define_untyped("minijam_fetch", move |caller| {
            let output = caller.instance.reg(Reg::A0) as u32;
            let offset = caller.instance.reg(Reg::A1) as usize;
            let capacity = caller.instance.reg(Reg::A2) as usize;
            let mode = caller.instance.reg(Reg::A3);
            let index = caller.instance.reg(Reg::A4);
            let value = if mode == 13 && index == 0 {
                payload.as_slice()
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
        .context("registering deterministic JAM host shim")?;
    linker.define_fallback(|caller, _| {
        caller.instance.set_reg(Reg::A0, u64::MAX);
        Ok(())
    });
    let pre = linker
        .instantiate_pre(&module)
        .context("linking PVM artifact")?;
    let mut instance = pre.instantiate().context("instantiating PVM artifact")?;
    // Match the pinned MiniJAM Stage-1 maximum work-item refine budget.
    // Local PolkaVM gas units remain diagnostic and are not chain tariff units.
    instance.set_gas(1_000_000_000);
    if export == "minijam_accumulate" {
        instance
            .call_typed_and_get_result::<(), _>(&mut (), export, ())
            .map_err(|error| anyhow::anyhow!("PVM execution: {error:?}"))?;
    } else if matches!(
        export,
        "minijam_refine" | "jamscript_plan_v1" | "jamscript_backend_metadata_v1"
    ) {
        if let Err(error) = instance.call_typed_and_get_result::<u64, _>(&mut (), export, ()) {
            let program_counter = instance.program_counter();
            if matches!(&error, PvmCallError::NotEnoughGas) {
                bail!("PVM_OUT_OF_GAS: PolkaVM execution exhausted its configured gas budget; program_counter={program_counter:?}");
            }
            if matches!(&error, PvmCallError::Trap) {
                if let Some(record) = read_guest_fault_record(&mut instance) {
                    let code = GuestFaultCodeV1::from_u32(record.code)
                        .map(GuestFaultCodeV1::as_str)
                        .unwrap_or("GUEST_FAULT_UNKNOWN");
                    let stage = GuestFaultStageV1::from_u32(record.stage)
                        .map(GuestFaultStageV1::as_str)
                        .unwrap_or("unknown");
                    bail!(
                        "{code}: stage={stage} requestedBytes={} alignment={} heapCommittedBytes={} heapMaxBytes={} allocatorLiveRequestedBytes={} allocatorHighWaterRequestedBytes={} allocatorCumulativeRequestedBytes={}",
                        record.requested_bytes,
                        record.alignment,
                        record.heap_committed_bytes,
                        record.heap_max_bytes,
                        record.live_requested_bytes,
                        record.high_water_requested_bytes,
                        record.cumulative_requested_bytes,
                    );
                }
                bail!("PVM_TRAP: {export}: execution trapped at {program_counter:?}; guest fault diagnostics unavailable");
            }
            bail!("PVM execution: {error:?}; program_counter={program_counter:?}");
        }
        let pointer = instance.reg(Reg::A0) as u32;
        let size = instance.reg(Reg::A1) as u32;
        let output = instance
            .read_memory(pointer, size)
            .context("reading PVM execution result")?;
        if output.is_empty() {
            bail!("PVM execution returned an empty result");
        }
        if let Some(path) = result_path {
            fs::write(path, &output).with_context(|| format!("writing {}", path.display()))?;
        }
        println!("PVM_RESULT_BYTES={}", output.len());
    } else {
        let value = instance
            .call_typed_and_get_result::<u64, _>(&mut (), export, ())
            .map_err(|error| anyhow::anyhow!("PVM execution: {error:?}"))?;
        println!("PVM_RESULT={value}");
    }
    println!("PVM_EXPORT={export}");
    println!("PVM_EXECUTION=PASS");
    Ok(())
}

fn read_guest_fault_record(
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
    let record = GuestFaultRecordV1::decode(&bytes).ok()?;
    (record.code != 0).then_some(record)
}

fn empty_refine_input() -> Vec<u8> {
    let plan = [1u8, 0, 0, 0, 0];
    let mut witness = Vec::with_capacity(46);
    witness.push(1);
    witness.extend_from_slice(&[0; 32]);
    witness.extend_from_slice(&(plan.len() as u32).to_le_bytes());
    witness.extend_from_slice(&plan);
    witness.extend_from_slice(&0u32.to_le_bytes());
    let mut input = Vec::with_capacity(55);
    input.push(1);
    input.extend_from_slice(&(witness.len() as u32).to_le_bytes());
    input.extend_from_slice(&witness);
    input.extend_from_slice(&0u32.to_le_bytes());
    input
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

fn inspect(bundle: &Path) -> Result<()> {
    let files = verify_deployment_bundle(bundle)?;
    let read_json = |name: &str| -> Result<serde_json::Value> {
        let path = bundle.join(name);
        serde_json::from_slice(
            &fs::read(&path).with_context(|| format!("reading {}", path.display()))?,
        )
        .with_context(|| format!("decoding {}", path.display()))
    };
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "verified": true,
            "files": files.len(),
            "build": read_json("build.json")?,
            "protocol": read_json("protocol-v0.json")?,
            "builder": read_json("builder.json")?,
        }))?
    );
    Ok(())
}

fn network_command(command: NetworkCommand) -> Result<()> {
    match command {
        NetworkCommand::List { path, json } => {
            let manifest = read_manifest(&path)?;
            let networks = manifest.networks.unwrap_or_default();
            if json {
                let values = networks
                    .iter()
                    .map(|(name, config)| {
                        serde_json::json!({
                            "name": name,
                            "kind": config.kind,
                            "deploymentRpc": config.deployment_rpc.as_deref().map(redact_url),
                            "nodeRpc": config.node_rpc.as_deref().map(redact_url),
                            "default": manifest.deployment.as_ref()
                                .and_then(|deployment| deployment.default_network.as_deref())
                                == Some(name.as_str()),
                        })
                    })
                    .collect::<Vec<_>>();
                println!("{}", serde_json::to_string_pretty(&values)?);
            } else if networks.is_empty() {
                println!("No deployment networks configured.");
                println!("Add [networks.<name>] to jamscript.toml.");
            } else {
                println!("{:<20} {:<10} DEPLOYMENT", "NAME", "KIND");
                for (name, config) in networks {
                    println!(
                        "{:<20} {:<10} {}",
                        name,
                        config.kind,
                        config
                            .deployment_rpc
                            .as_deref()
                            .map(redact_url)
                            .unwrap_or_else(|| "not configured".into())
                    );
                }
            }
            Ok(())
        }
        NetworkCommand::Show { name, path, json } => {
            let manifest = read_manifest(&path)?;
            let resolved = resolve_network(
                manifest.networks.as_ref(),
                manifest.deployment.as_ref(),
                NetworkOverrides {
                    network: Some(name.clone()),
                    ..NetworkOverrides::default()
                },
            )
            .map_err(|error| anyhow::anyhow!(error.to_string()))?;
            let is_default = manifest
                .deployment
                .as_ref()
                .and_then(|deployment| deployment.default_network.as_deref())
                == Some(name.as_str());
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "name": name,
                        "kind": resolved.kind.to_string(),
                        "deploymentRpc": redact_url(&resolved.deployment_rpc),
                        "nodeRpc": resolved.node_rpc.as_deref().map(redact_url),
                        "backendRpc": resolved.backend_rpc.as_deref().map(redact_url),
                        "genesisHash": resolved.genesis_hash,
                        "default": is_default,
                    }))?
                );
            } else {
                println!("Name\n  {name}");
                println!("Kind\n  {}", resolved.kind);
                println!("Deployment RPC\n  {}", redact_url(&resolved.deployment_rpc));
                println!(
                    "Node RPC\n  {}",
                    resolved
                        .node_rpc
                        .as_deref()
                        .map(redact_url)
                        .unwrap_or_else(|| "not configured".into())
                );
                println!(
                    "Backend RPC\n  {}",
                    resolved
                        .backend_rpc
                        .as_deref()
                        .map(redact_url)
                        .unwrap_or_else(|| "not configured".into())
                );
                println!(
                    "Genesis pin\n  {}",
                    resolved.genesis_hash.as_deref().unwrap_or("not configured")
                );
            }
            Ok(())
        }
    }
}

fn deploy(options: DeployOptions) -> Result<()> {
    let DeployOptions {
        path,
        network,
        kind,
        deployment_rpc,
        node_rpc,
        backend_rpc,
        artifact,
        timeout,
        json,
    } = options;
    let project_root = path
        .canonicalize()
        .with_context(|| format!("locating JamScript project {}", path.display()))?;
    let manifest = read_manifest(&project_root)?;
    let artifact_dir = if artifact.is_absolute() {
        artifact
    } else {
        project_root.join(artifact)
    };
    let service_artifact =
        load_service_artifact(&artifact_dir).map_err(|error| anyhow::anyhow!(error.to_string()))?;
    let resolved = resolve_network(
        manifest.networks.as_ref(),
        manifest.deployment.as_ref(),
        NetworkOverrides {
            network,
            kind,
            deployment_rpc,
            node_rpc,
            backend_rpc,
        },
    )
    .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    let timeout = parse_duration(&timeout)?;
    if !json {
        println!("JamScript Deployment\n");
        println!("Network");
        println!("  Name: {}", resolved.display_name());
        println!("  Kind: {}", resolved.kind);
        println!("  Endpoint: {}", redact_url(&resolved.deployment_rpc));
        println!(
            "  Identity: {}",
            if resolved.genesis_hash.is_some() {
                "pinned; verifying"
            } else {
                "unpinned"
            }
        );
        println!("\nArtifact");
        println!("  {}", service_artifact.blob_path.display());
        println!(
            "  Code hash: {}",
            jamscript_deployment::hash_hex(&service_artifact.code_hash)
        );
        println!("  Artifact verification: PASS");
        println!("\nSubmitting deployment...");
    }
    let backend_rpc = resolved.backend_rpc.clone();
    let result = DeploymentEngine::new(CurlJsonRpcTransport)
        .deploy(resolved, service_artifact.clone(), timeout)
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    let record = jamscript_deployment::write_deployment_record(&project_root, &result)
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    let backend_registration = if let Some(endpoint) = backend_rpc {
        Some(
            match register_backend_service_with_network_domain(
                &CurlJsonRpcTransport,
                &endpoint,
                result.service_id,
                &service_artifact,
                timeout,
                result.network.network_domain.as_deref(),
            ) {
                Ok(value) => serde_json::json!({"status": "PASS", "result": value}),
                Err(error) => serde_json::json!({"status": "FAILED", "error": error.to_string()}),
            },
        )
    } else {
        None
    };
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "status": "PASS",
                "network": {
                    "name": result.network.name,
                    "kind": result.network.kind,
                    "genesisHash": result.network.genesis_hash,
                    "networkDomain": result.network.network_domain,
                    "identity": format!("{:?}", result.network.verification).to_ascii_lowercase(),
                },
                "serviceId": result.service_id,
                "codeHash": result.code_hash,
                "finalized": result.finalized,
                "finalizedBlock": result.finalized_context,
                "operationId": result.operation_id,
                "backendRegistration": backend_registration,
                "record": record,
            }))?
        );
    } else {
        println!("  PASS");
        println!("\nService");
        println!("  ID: {}", result.service_id);
        println!("\nFinalization");
        println!("  {}", if result.finalized { "PASS" } else { "FAIL" });
        println!(
            "  Block: {}",
            result
                .finalized_context
                .as_ref()
                .map(|context| format!("{} ({})", context.block_hash, context.block_number))
                .unwrap_or_else(|| "not reported".into())
        );
        println!("Code identity\n  PASS");
        println!(
            "Network identity\n  {}",
            if result.network.verification == jamscript_deployment::IdentityVerification::Verified {
                "VERIFIED"
            } else {
                "UNPINNED"
            }
        );
        println!("\nDeployment record\n  {}", record.display());
        println!(
            "\nBackend registration\n  {}",
            if backend_registration.is_some() {
                if backend_registration
                    .as_ref()
                    .and_then(|value| value.get("status"))
                    .and_then(serde_json::Value::as_str)
                    == Some("PASS")
                {
                    "PASS"
                } else {
                    "FAILED (on-chain deployment remains finalized)"
                }
            } else {
                "not configured"
            }
        );
        println!("\nDEPLOYMENT=PASS");
    }
    Ok(())
}

fn parse_duration(value: &str) -> Result<std::time::Duration> {
    let value = value.trim();
    let split = value
        .trim_end_matches(|character: char| character.is_ascii_alphabetic())
        .len();
    let (number, unit) = value.split_at(split);
    let seconds = number
        .parse::<u64>()
        .with_context(|| format!("invalid deployment timeout '{value}'"))?;
    let multiplier = match unit {
        "" | "s" => 1,
        "m" => 60,
        "h" => 60 * 60,
        _ => bail!("invalid deployment timeout unit '{unit}'; use seconds, minutes, or hours"),
    };
    let seconds = seconds
        .checked_mul(multiplier)
        .ok_or_else(|| anyhow::anyhow!("deployment timeout is too large"))?;
    if seconds == 0 {
        bail!("deployment timeout must be greater than zero");
    }
    Ok(std::time::Duration::from_secs(seconds))
}

fn read_manifest(path: &Path) -> Result<Manifest> {
    let manifest_path = path.join("jamscript.toml");
    let manifest: Manifest = toml::from_str(
        &fs::read_to_string(&manifest_path)
            .with_context(|| format!("reading {}", manifest_path.display()))?,
    )?;
    validate_networks(manifest.networks.as_ref(), manifest.deployment.as_ref())
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    if let Some(management) = &manifest.management {
        match management.mode.as_str() {
            "deployer" => {
                if let Some(account) = management.account.as_deref() {
                    parse_hash(account).with_context(|| {
                        "[management] deployer account must be a 32-byte hex key"
                    })?;
                }
            }
            "immutable" => {
                if management.account.is_some() {
                    bail!("[management] account is not valid with mode = \"immutable\"");
                }
            }
            "key" => {
                let account = management
                    .account
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("[management] key mode requires account"))?;
                parse_hash(account)
                    .with_context(|| "[management] account must be a 32-byte hex key")?;
            }
            mode => bail!("unsupported management mode `{mode}`"),
        }
    }
    Ok(manifest)
}

fn load(path: &Path) -> Result<(Manifest, jamscript_ir::ServiceIr)> {
    let manifest = read_manifest(path)?;
    let backend = manifest
        .compiler
        .as_ref()
        .map(|config| config.backend.as_str());
    if manifest.package.language != "0.2" && manifest.package.language != "0.3" {
        bail!(
            "unsupported JamScript language version {}; supported versions: 0.2, 0.3",
            manifest.package.language
        );
    }
    if backend != Some("scriptc") {
        bail!(
            "JamScript language {} requires [compiler] backend = \"scriptc\"",
            manifest.package.language
        );
    }
    let source_path = path.join(&manifest.package.entry);
    let source = fs::read_to_string(&source_path)
        .with_context(|| format!("reading {}", source_path.display()))?;
    let native_modules = manifest
        .native
        .as_ref()
        .map(|modules| modules.keys().cloned().collect::<Vec<_>>())
        .unwrap_or_default();
    let ir = match manifest.package.language.as_str() {
        "0.2" => parse_service_v02(
            &source,
            &manifest.package.name,
            &manifest.package.version,
            &native_modules,
        ),
        "0.3" => parse_service_v03(
            &source,
            &manifest.package.name,
            &manifest.package.version,
            &native_modules,
        ),
        _ => unreachable!("manifest language was validated above"),
    }
    .map_err(|e| anyhow::anyhow!("{}: {e}", source_path.display()))?;
    Ok((manifest, ir))
}

fn load_service_identity(path: &Path) -> Result<(ServiceKeyV1, [u8; 32])> {
    let metadata_path = path.join(".jamscript/service.json");
    let metadata: ServiceMetadata = serde_json::from_str(
        &fs::read_to_string(&metadata_path)
            .with_context(|| format!("reading {}", metadata_path.display()))?,
    )?;
    if (metadata.version != 1 && metadata.version != 2) || metadata.name.is_empty() {
        bail!("invalid service metadata in {}", metadata_path.display());
    }
    let bytes = parse_hash(&metadata.service_key)?;
    let instance_id = match metadata.instance_id {
        Some(value) => parse_hash(&value)?,
        None => {
            let mut generated = [0u8; 32];
            getrandom::fill(&mut generated)
                .map_err(|error| anyhow::anyhow!("generating service instance id: {error:?}"))?;
            let updated = serde_json::json!({
                "version": 2,
                "serviceKey": format!("0x{}", encode_hex(&bytes)),
                "instanceId": format!("0x{}", encode_hex(&generated)),
                "name": metadata.name,
            });
            fs::write(metadata_path, serde_json::to_vec_pretty(&updated)?)?;
            generated
        }
    };
    Ok((ServiceKeyV1::new(bytes), instance_id))
}

fn new_project(name: &str) -> Result<()> {
    let root = PathBuf::from(name);
    if root.exists() {
        bail!("directory already exists: {}", root.display());
    }
    fs::create_dir_all(root.join("src"))?;
    fs::create_dir_all(root.join(".jamscript"))?;
    let mut service_key = [0u8; 32];
    getrandom::fill(&mut service_key)
        .map_err(|error| anyhow::anyhow!("generating service key: {error:?}"))?;
    let mut instance_id = [0u8; 32];
    getrandom::fill(&mut instance_id)
        .map_err(|error| anyhow::anyhow!("generating service instance id: {error:?}"))?;
    let service_key = service_key
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    fs::write(
        root.join("jamscript.toml"),
        format!(
            "[package]\nname = \"{name}\"\nversion = \"0.2.0\"\nentry = \"src/service.ts\"\nlanguage = \"0.2\"\n\n[compiler]\nbackend = \"scriptc\"\n\n[management]\nmode = \"deployer\"\n\n[deployment]\ndefault_network = \"local\"\n\n[networks.local]\nkind = \"minijam\"\ndeployment_rpc = \"http://127.0.0.1:8080\"\nnode_rpc = \"http://127.0.0.1:9944\"\nbackend_rpc = \"http://127.0.0.1:8090\"\n"
        ),
    )?;
    fs::write(root.join("src/service.ts"), "import { action, wallet, u64 } from \"jam\";\n\nexport const increment = action({\n  auth: wallet(),\n  input: { value: u64 },\n  execute(ctx, input) {\n    return input.value + 1;\n  },\n});\n")?;
    fs::write(
        root.join(".jamscript/service.json"),
        format!("{{\n  \"version\": 2,\n  \"serviceKey\": \"0x{service_key}\",\n  \"instanceId\": \"0x{}\",\n  \"name\": \"{name}\"\n}}\n", encode_hex(&instance_id)),
    )?;
    println!("created {}", root.display());
    Ok(())
}

fn build(path: &Path, output: &Path) -> Result<()> {
    let (manifest, ir) = load(path)?;
    let managed_toolchain = if std::env::var("JAMSCRIPT_DEV_TOOLCHAIN").as_deref() == Ok("1") {
        None
    } else {
        let manager = ToolchainManager::new()?;
        let status = manager.status();
        if !status.installed {
            println!(
                "JamScript toolchain is not installed for {}.",
                status.platform
            );
            println!("Installing the exact managed toolchain...");
        }
        Some(manager.resolve()?)
    };
    let (service_key, service_instance_id) = load_service_identity(path)?;
    let management_policy = resolve_management_policy(manifest.management.as_ref(), &service_key)?;
    let memory_budget = resolve_guest_memory_budget(manifest.guest.as_ref())?;
    let context = ArtifactBuildContext {
        service_key: service_key.into_bytes(),
        service_instance_id,
        management_policy,
        diagnostic: std::env::var_os("JAMSCRIPT_DIAGNOSTIC_GUEST").is_some(),
        memory_budget,
    };
    fs::create_dir_all(output)?;
    let abi = abi_for_language(&ir, &ir.language_version)?;
    fs::write(
        output.join("service.abi.json"),
        serde_json::to_vec_pretty(&abi)?,
    )?;
    let legacy_cargo_guest = std::env::var("JAMSCRIPT_GUEST_BUILD_MODE").as_deref() == Ok("cargo");
    if managed_toolchain.is_none() || legacy_cargo_guest {
        fs::write(
            output.join("generated_service.rs"),
            jamscript_codegen_rust::generate_no_std_rust_with_scriptc_context(&ir, context)
                .map_err(|e| anyhow::anyhow!(e))?,
        )?;
        fs::write(
            output.join("generated_builder_application.rs"),
            generate_builder_application_rust(&ir, context).map_err(|e| anyhow::anyhow!(e))?,
        )?;
    }
    let project_root = path
        .canonicalize()
        .with_context(|| format!("canonicalizing project root {}", path.display()))?;
    let native_modules = resolve_native_modules(&project_root, manifest.native.as_ref())?;
    let target = match managed_toolchain.as_ref() {
        Some(toolchain) => JamTarget::from_installed_toolchain(toolchain),
        None => JamTarget::new(),
    };
    target
        .build_scriptc_probe(&project_root, &ir, context, output, &native_modules)
        .context("JAM target build")?;
    println!("built {}", output.display());
    Ok(())
}

fn resolve_guest_memory_budget(config: Option<&GuestConfig>) -> Result<GuestMemoryBudgetV1> {
    let memory = config.and_then(|guest| guest.memory.as_ref());
    let budget = GuestMemoryBudgetV1 {
        heap_initial_bytes: memory
            .and_then(|memory| memory.heap_initial_bytes)
            .unwrap_or(GuestMemoryBudgetV1::DEFAULT.heap_initial_bytes),
        heap_max_bytes: memory
            .and_then(|memory| memory.heap_max_bytes)
            .unwrap_or(GuestMemoryBudgetV1::DEFAULT.heap_max_bytes),
    };
    budget.validate().map_err(|error| {
        anyhow::anyhow!(
            "invalid [guest.memory] heap budget (heap_initial_bytes={}, heap_max_bytes={}): {error:?}",
            budget.heap_initial_bytes,
            budget.heap_max_bytes
        )
    })?;
    Ok(budget)
}

fn resolve_management_policy(
    config: Option<&ManagementConfig>,
    service_key: &ServiceKeyV1,
) -> Result<ManagementPolicyConfig> {
    let Some(config) = config else {
        return Ok(ManagementPolicyConfig::Immutable);
    };
    match config.mode.as_str() {
        "immutable" => Ok(ManagementPolicyConfig::Immutable),
        "key" => Ok(ManagementPolicyConfig::Key {
            account: parse_hash(
                config
                    .account
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("[management] key mode requires account"))?,
            )?,
        }),
        "deployer" => {
            let account = config
                .account
                .as_deref()
                .map(parse_hash)
                .transpose()?
                .or_else(|| {
                    std::env::var("JAMSCRIPT_DEPLOYER_ACCOUNT")
                        .ok()
                        .and_then(|value| parse_hash(&value).ok())
                })
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "[management] deployer requires account or JAMSCRIPT_DEPLOYER_ACCOUNT"
                    )
                })?;
            if account == service_key.into_bytes() {
                bail!("[management] deployer account must be a wallet public key, not serviceKey");
            }
            Ok(ManagementPolicyConfig::Key { account })
        }
        mode => bail!("unsupported management mode `{mode}`"),
    }
}

fn resolve_native_modules(
    root: &Path,
    configs: Option<&BTreeMap<String, NativeConfig>>,
) -> Result<Vec<NativeModule>> {
    let Some(configs) = configs else {
        return Ok(Vec::new());
    };
    let root = root
        .canonicalize()
        .with_context(|| format!("canonicalizing project root {}", root.display()))?;
    configs
        .iter()
        .map(|(name, config)| {
            if config.language != "c" {
                bail!("native module `{name}` must use language = \"c\"");
            }
            if config.sources.is_empty() {
                bail!("native module `{name}` must declare at least one source");
            }
            let sources = config
                .sources
                .iter()
                .map(|value| resolve_project_path(&root, value, "native source"))
                .collect::<Result<Vec<_>>>()?;
            let include_dirs = config
                .include_dirs
                .iter()
                .map(|value| resolve_project_path(&root, value, "native include directory"))
                .collect::<Result<Vec<_>>>()?;
            Ok(NativeModule {
                name: name.clone(),
                sources,
                include_dirs,
            })
        })
        .collect()
}

fn resolve_project_path(root: &Path, value: &str, kind: &str) -> Result<PathBuf> {
    let relative = Path::new(value);
    if relative.is_absolute() {
        bail!("{kind} `{value}` must be relative to the project root");
    }
    let path = root
        .join(relative)
        .canonicalize()
        .with_context(|| format!("resolving {kind} `{value}`"))?;
    if !path.starts_with(root) {
        bail!("{kind} `{value}` escapes the project root");
    }
    Ok(path)
}

fn parse_hash(value: &str) -> Result<[u8; 32]> {
    let value = value.strip_prefix("0x").unwrap_or(value);
    if value.len() != 64 {
        bail!("genesis_hash must contain exactly 32 bytes of hexadecimal data");
    }
    let mut hash = [0u8; 32];
    for (index, byte) in hash.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16)
            .with_context(|| "genesis_hash contains invalid hexadecimal data")?;
    }
    Ok(hash)
}

fn encode_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn profile(
        deployment_rpc: &str,
        node_rpc: &str,
        genesis_hash: Option<String>,
    ) -> NetworkConfig {
        NetworkConfig {
            kind: "minijam".into(),
            deployment_rpc: Some(deployment_rpc.into()),
            node_rpc: Some(node_rpc.into()),
            backend_rpc: None,
            genesis_hash,
        }
    }

    fn manifest() -> Manifest {
        Manifest {
            package: Package {
                name: "network-fixture".into(),
                version: "0.1.0".into(),
                entry: "src/service.ts".into(),
                language: "0.2".into(),
            },
            compiler: None,
            guest: None,
            native: None,
            management: None,
            networks: Some(BTreeMap::from([
                (
                    "local".into(),
                    profile("http://127.0.0.1:8080", "http://127.0.0.1:9944", None),
                ),
                (
                    "testnet".into(),
                    profile("http://127.0.0.1:18080", "http://127.0.0.1:19944", None),
                ),
            ])),
            deployment: Some(DeploymentConfig {
                default_network: Some("local".into()),
            }),
        }
    }

    #[test]
    fn backend_start_testnet_profile_resolves_to_concrete_endpoints() {
        let resolved =
            resolve_backend_network(&manifest(), Some("testnet".into()), None, None).unwrap();
        assert_eq!(resolved.display_name(), "testnet");
        assert_eq!(resolved.node_rpc.as_deref(), Some("http://127.0.0.1:19944"));
        assert_eq!(resolved.deployment_rpc, "http://127.0.0.1:18080");

        let command = backend_command(
            Path::new("jamscript-service-backend"),
            resolved.node_rpc.as_deref().unwrap(),
            &resolved.deployment_rpc,
            None,
            None,
            &[],
        );
        let args = command
            .get_args()
            .map(|value| value.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert!(args
            .windows(2)
            .any(|pair| pair == ["--node-rpc", "http://127.0.0.1:19944"]));
        assert!(args
            .windows(2)
            .any(|pair| pair == ["--formal-rpc", "http://127.0.0.1:18080"]));
        assert!(!args.iter().any(|value| value == "--network"));
        assert!(!args
            .iter()
            .any(|value| value == "testnet" || value == "local"));
    }

    #[test]
    fn backend_start_defaults_to_the_manifest_local_profile() {
        let resolved = resolve_backend_network(&manifest(), None, None, None).unwrap();
        assert_eq!(resolved.display_name(), "local");
        assert_eq!(resolved.node_rpc.as_deref(), Some("http://127.0.0.1:9944"));
        assert_eq!(resolved.deployment_rpc, "http://127.0.0.1:8080");

        let command = backend_command(
            Path::new("jamscript-service-backend"),
            resolved.node_rpc.as_deref().unwrap(),
            &resolved.deployment_rpc,
            None,
            None,
            &[],
        );
        let args = command
            .get_args()
            .map(|value| value.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert!(args
            .windows(2)
            .any(|pair| pair == ["--node-rpc", "http://127.0.0.1:9944"]));
        assert!(args
            .windows(2)
            .any(|pair| pair == ["--formal-rpc", "http://127.0.0.1:8080"]));
        assert!(!args.iter().any(|value| value == "--network"));
    }

    #[test]
    fn backend_profile_requires_a_configured_network_and_concrete_endpoints() {
        let mut fixture = manifest();
        fixture.networks = None;
        let error = resolve_backend_network(&fixture, None, None, None).unwrap_err();
        assert!(error
            .to_string()
            .contains("network 'local' is not configured"));

        let mut fixture = manifest();
        fixture.networks.as_mut().unwrap().remove("local");
        let error = resolve_backend_network(&fixture, None, None, None).unwrap_err();
        assert!(error
            .to_string()
            .contains("network 'local' is not configured"));
    }

    #[test]
    fn guest_memory_budget_defaults_and_accepts_project_overrides() {
        let default_manifest: Manifest = toml::from_str(
            "[package]\nname='memory-fixture'\nversion='0.1.0'\nentry='src/service.ts'\nlanguage='0.2'\n",
        )
        .unwrap();
        assert_eq!(
            resolve_guest_memory_budget(default_manifest.guest.as_ref()).unwrap(),
            GuestMemoryBudgetV1::DEFAULT
        );

        let configured_manifest: Manifest = toml::from_str(
            "[package]\nname='memory-fixture'\nversion='0.1.0'\nentry='src/service.ts'\nlanguage='0.2'\n[guest.memory]\nheap_initial_bytes=2097152\nheap_max_bytes=33554432\n",
        )
        .unwrap();
        assert_eq!(
            resolve_guest_memory_budget(configured_manifest.guest.as_ref()).unwrap(),
            GuestMemoryBudgetV1 {
                heap_initial_bytes: 2 * 1024 * 1024,
                heap_max_bytes: 32 * 1024 * 1024,
            }
        );
    }

    #[test]
    fn guest_memory_budget_reports_invalid_project_values() {
        let configured_manifest: Manifest = toml::from_str(
            "[package]\nname='memory-fixture'\nversion='0.1.0'\nentry='src/service.ts'\nlanguage='0.2'\n[guest.memory]\nheap_initial_bytes=2097153\nheap_max_bytes=33554432\n",
        )
        .unwrap();
        let error = resolve_guest_memory_budget(configured_manifest.guest.as_ref()).unwrap_err();
        assert!(error
            .to_string()
            .contains("invalid [guest.memory] heap budget"));
        assert!(error.to_string().contains("2097153"));
    }

    #[test]
    fn backend_cli_endpoint_overrides_beat_profile_values() {
        let resolved = resolve_backend_network(
            &manifest(),
            Some("testnet".into()),
            Some("http://cli-node:19944".into()),
            Some("http://cli-formal:18080".into()),
        )
        .unwrap();
        assert_eq!(resolved.display_name(), "testnet");
        assert_eq!(resolved.node_rpc.as_deref(), Some("http://cli-node:19944"));
        assert_eq!(resolved.deployment_rpc, "http://cli-formal:18080");
    }

    struct MockGenesisTransport {
        value: serde_json::Value,
        calls: Mutex<Vec<(String, String, serde_json::Value)>>,
    }

    impl JsonRpcTransport for MockGenesisTransport {
        fn call(
            &self,
            endpoint: &str,
            method: &str,
            params: serde_json::Value,
            _timeout: std::time::Duration,
            mutating: bool,
        ) -> Result<serde_json::Value, jamscript_deployment::DeploymentError> {
            assert!(!mutating);
            self.calls.lock().unwrap().push((
                endpoint.to_owned(),
                method.to_owned(),
                params.clone(),
            ));
            Ok(self.value.clone())
        }
    }

    #[test]
    fn configured_genesis_pin_is_checked_against_node_rpc_before_backend_start() {
        let transport = MockGenesisTransport {
            value: serde_json::json!(format!("0x{}", "bb".repeat(32))),
            calls: Mutex::new(Vec::new()),
        };
        let error = verify_backend_genesis_pin(
            &transport,
            "http://127.0.0.1:19944",
            Some(&format!("0x{}", "aa".repeat(32))),
        )
        .unwrap_err();
        assert!(error
            .to_string()
            .contains("backend network genesis hash does not match jamscript.toml"));
        assert_eq!(
            *transport.calls.lock().unwrap(),
            vec![(
                "http://127.0.0.1:19944".into(),
                "chain_getBlockHash".into(),
                serde_json::json!([0]),
            )]
        );
    }

    #[test]
    fn backend_genesis_pin_accepts_the_node_identity_when_it_matches() {
        let expected = format!("0x{}", "ab".repeat(32));
        let transport = MockGenesisTransport {
            value: serde_json::json!(expected),
            calls: Mutex::new(Vec::new()),
        };
        verify_backend_genesis_pin(
            &transport,
            "http://127.0.0.1:19944",
            Some(&format!("0x{}", "ab".repeat(32))),
        )
        .unwrap();
    }
}
