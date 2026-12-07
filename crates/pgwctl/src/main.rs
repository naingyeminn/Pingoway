use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use chrono::Utc;
use clap::{Args, Parser, Subcommand};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use gateway_config::{
    compile_with_context, CompiledCredential, CompiledOAuth, CompiledOAuthClient, CompiledSnapshot,
    PolicyKind, SpecBundle, SNAPSHOT_SIGNING_CONTEXT,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Parser)]
#[command(
    name = "pgwctl",
    version,
    about = "Compile and sign Pingoway snapshots for disconnected data planes"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
#[allow(clippy::large_enum_variant)]
enum Command {
    /// Generate an Ed25519 signing key and public key.
    Keygen {
        #[arg(long, default_value = "keys")]
        out: PathBuf,
        /// Overwrite an existing key pair.
        #[arg(long)]
        force: bool,
    },
    /// Compile a ConfigRevision or raw bundle into a signed snapshot.
    Compile(CompileArgs),
    /// Print a summary of a compiled snapshot.
    Inspect { snapshot: PathBuf },
    /// Verify a snapshot signature and hash.
    Verify {
        snapshot: PathBuf,
        #[arg(long)]
        signature: Option<PathBuf>,
        #[arg(long)]
        pubkey: PathBuf,
    },
}

#[derive(Args)]
struct CompileArgs {
    /// ConfigRevision YAML (spec.gateway, spec.sequence, spec.bundle).
    #[arg(long, conflicts_with = "bundle")]
    revision: Option<PathBuf>,
    /// Raw SpecBundle YAML. Requires --gateway and --sequence.
    #[arg(long)]
    bundle: Option<PathBuf>,
    #[arg(long)]
    gateway: Option<String>,
    #[arg(long)]
    sequence: Option<u64>,
    /// OAuth clients and static consumer API keys.
    #[arg(long)]
    auth: Option<PathBuf>,
    /// Output directory. Writes snapshot.json, snapshot.json.sig, manifest.json.
    #[arg(long)]
    out: PathBuf,
    #[arg(long)]
    signing_key: Option<PathBuf>,
    #[arg(long)]
    allow_unsigned: bool,
    /// Trust this CA when fetching OIDC discovery.
    #[arg(long)]
    ca_file: Option<PathBuf>,
    #[arg(long)]
    jwks_override: Option<String>,
    #[arg(long)]
    token_endpoint_override: Option<String>,
    #[arg(long)]
    no_discovery: bool,
    #[arg(long)]
    auth_generation: Option<u64>,
    /// Override the snapshot timestamp (RFC 3339) for reproducible artifacts.
    #[arg(long)]
    generated_at: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct AuthConfig {
    #[serde(default)]
    oauth: Option<OAuthConfig>,
    #[serde(default)]
    consumers: Vec<ConsumerConfig>,
    #[serde(default)]
    credentials: Vec<CompiledCredential>,
}

#[derive(Debug, Deserialize, Default)]
struct OAuthConfig {
    issuer: Option<String>,
    jwks: Option<String>,
    #[serde(default, rename = "tokenEndpoint")]
    token_endpoint: Option<String>,
    #[serde(default)]
    audiences: Vec<String>,
    #[serde(default)]
    clients: Vec<OAuthClientConfig>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OAuthClientConfig {
    client_id: String,
    consumer: String,
}

#[derive(Debug, Deserialize)]
struct ConsumerConfig {
    name: String,
    #[serde(default)]
    keys: Vec<ApiKeyConfig>,
}

#[derive(Debug, Deserialize)]
struct ApiKeyConfig {
    key: String,
    #[serde(default)]
    scopes: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct RevisionDoc {
    spec: RevisionSpec,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RevisionSpec {
    gateway: Option<String>,
    sequence: Option<u64>,
    bundle: SpecBundle,
}

#[derive(Debug, Deserialize)]
struct Discovery {
    issuer: String,
    jwks_uri: String,
    token_endpoint: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    gateway: String,
    sequence: u64,
    hash: String,
    generated_at: String,
    signed: bool,
    public_key: Option<String>,
    source_revision: Option<String>,
}

#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Keygen { out, force } => keygen(&out, force),
        Command::Compile(args) => compile(args).await,
        Command::Inspect { snapshot } => inspect(&snapshot),
        Command::Verify {
            snapshot,
            signature,
            pubkey,
        } => verify(&snapshot, signature, &pubkey),
    }
}

fn keygen(out: &Path, force: bool) -> Result<()> {
    let secret_path = out.join("pgwctl.key");
    let public_path = out.join("pgwctl.pub");
    if !force && (secret_path.exists() || public_path.exists()) {
        bail!(
            "{} already exists; pass --force to overwrite it",
            if secret_path.exists() {
                secret_path.display()
            } else {
                public_path.display()
            }
        );
    }

    let mut secret = [0u8; 32];
    for chunk in secret.chunks_mut(8) {
        chunk.copy_from_slice(&rand::random::<u64>().to_le_bytes());
    }
    let signing = SigningKey::from_bytes(&secret);
    let public = signing.verifying_key().to_bytes();

    fs::create_dir_all(out).with_context(|| format!("creating {}", out.display()))?;
    write_private(&secret_path, STANDARD.encode(secret).as_bytes())?;
    fs::write(&public_path, STANDARD.encode(public))?;

    println!("wrote {}", secret_path.display());
    println!("wrote {}", public_path.display());
    Ok(())
}

async fn compile(args: CompileArgs) -> Result<()> {
    let (gateway, sequence, bundle, source_revision) = read_bundle(&args)?;
    let auth = match args.auth.as_deref() {
        Some(path) => serde_yaml::from_reader::<_, AuthConfig>(
            fs::File::open(path).with_context(|| format!("opening {}", path.display()))?,
        )
        .with_context(|| format!("parsing {}", path.display()))?,
        None => AuthConfig::default(),
    };

    let oauth = resolve_oauth(&args, &auth).await?;
    let credentials = resolve_credentials(&auth)?;
    validate_disconnected_policies(&bundle, oauth.as_ref())?;

    let now = args
        .generated_at
        .clone()
        .unwrap_or_else(|| Utc::now().to_rfc3339());
    let mut snapshot =
        compile_with_context(&bundle, &gateway, sequence, &now, &credentials, oauth, &[]).map_err(
            |errors| {
                let messages = errors
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("; ");
                anyhow!("snapshot validation failed: {messages}")
            },
        )?;

    if let Some(generation) = args.auth_generation {
        snapshot = snapshot.with_auth_generation(generation);
    }

    let snapshot_bytes = serde_json::to_vec_pretty(&snapshot)?;
    fs::create_dir_all(&args.out).with_context(|| format!("creating {}", args.out.display()))?;
    let snapshot_path = args.out.join("snapshot.json");
    write_atomic(&snapshot_path, &snapshot_bytes)?;

    let signed = if let Some(key_path) = args.signing_key.as_deref() {
        let signing = read_signing_key(key_path)?;
        let signature = signing.sign(&signing_message(&snapshot_bytes));
        write_atomic(
            &args.out.join("snapshot.json.sig"),
            STANDARD.encode(signature.to_bytes()).as_bytes(),
        )?;
        true
    } else if args.allow_unsigned {
        false
    } else {
        bail!("refusing to write an unsigned artifact; pass --signing-key or --allow-unsigned");
    };

    let public_key = args
        .signing_key
        .as_deref()
        .map(read_signing_key)
        .transpose()?
        .map(|signing| STANDARD.encode(signing.verifying_key().to_bytes()));

    let manifest = Manifest {
        gateway,
        sequence,
        hash: snapshot.hash.clone(),
        generated_at: now,
        signed,
        public_key,
        source_revision,
    };
    write_atomic(
        &args.out.join("manifest.json"),
        &serde_json::to_vec_pretty(&manifest)?,
    )?;

    println!(
        "compiled gateway={} sequence={} hash={} signed={}",
        manifest.gateway, manifest.sequence, manifest.hash, manifest.signed
    );
    println!("wrote {}", snapshot_path.display());
    Ok(())
}

fn read_bundle(args: &CompileArgs) -> Result<(String, u64, SpecBundle, Option<String>)> {
    match (args.revision.as_deref(), args.bundle.as_deref()) {
        (Some(revision), None) => {
            let raw = fs::read_to_string(revision)
                .with_context(|| format!("reading {}", revision.display()))?;
            let value: serde_yaml::Value = serde_yaml::from_str(&raw)
                .with_context(|| format!("parsing {}", revision.display()))?;
            let doc: RevisionDoc = if value
                .get("spec")
                .and_then(|spec| spec.get("bundle"))
                .is_some()
            {
                serde_yaml::from_value(value)
                    .with_context(|| format!("parsing ConfigRevision {}", revision.display()))?
            } else {
                bail!(
                    "{} is not a ConfigRevision; pass --bundle for a raw SpecBundle",
                    revision.display()
                );
            };

            let gateway = args.gateway.clone().or(doc.spec.gateway).ok_or_else(|| {
                anyhow!("--gateway is required when the revision omits spec.gateway")
            })?;
            let sequence = args.sequence.or(doc.spec.sequence).ok_or_else(|| {
                anyhow!("--sequence is required when the revision omits spec.sequence")
            })?;
            Ok((
                gateway,
                sequence,
                doc.spec.bundle,
                Some(revision.display().to_string()),
            ))
        }
        (None, Some(bundle)) => {
            let gateway = args
                .gateway
                .clone()
                .ok_or_else(|| anyhow!("--gateway is required with --bundle"))?;
            let sequence = args
                .sequence
                .ok_or_else(|| anyhow!("--sequence is required with --bundle"))?;
            let parsed: SpecBundle = serde_yaml::from_reader(
                fs::File::open(bundle).with_context(|| format!("opening {}", bundle.display()))?,
            )
            .with_context(|| format!("parsing {}", bundle.display()))?;
            Ok((gateway, sequence, parsed, None))
        }
        (None, None) => bail!("pass --revision or --bundle"),
        (Some(_), Some(_)) => bail!("--revision and --bundle are mutually exclusive"),
    }
}

async fn resolve_oauth(args: &CompileArgs, auth: &AuthConfig) -> Result<Option<CompiledOAuth>> {
    let Some(config) = auth.oauth.as_ref() else {
        return Ok(None);
    };

    let configured_issuer = config
        .issuer
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow!("oauth.issuer is required"))?;

    let mut issuer = configured_issuer.trim_end_matches('/').to_string();
    // Overrides are explicit configuration, so they win over both the auth file
    // and discovery. Apply them before deciding whether discovery is needed.
    let mut jwks = args.jwks_override.clone().or_else(|| config.jwks.clone());
    let mut token_endpoint = args
        .token_endpoint_override
        .clone()
        .or_else(|| config.token_endpoint.clone());

    if !args.no_discovery && (jwks.is_none() || token_endpoint.is_none()) {
        let discovery = fetch_discovery(&issuer, args.ca_file.as_deref()).await?;
        if discovery.issuer.trim_end_matches('/') != issuer {
            bail!(
                "OIDC discovery issuer `{}` does not match configured issuer `{issuer}`",
                discovery.issuer
            );
        }
        issuer = discovery.issuer.trim_end_matches('/').to_string();
        jwks.get_or_insert(discovery.jwks_uri);
        token_endpoint.get_or_insert(discovery.token_endpoint);
    }

    if args.no_discovery && (jwks.is_none() || token_endpoint.is_none()) {
        bail!("--no-discovery requires oauth.jwks and oauth.tokenEndpoint (or overrides)");
    }

    let jwks = jwks.ok_or_else(|| anyhow!("could not determine the JWKS URL"))?;

    let mut audiences: Vec<String> = config
        .audiences
        .iter()
        .map(|audience| audience.trim().to_string())
        .filter(|audience| !audience.is_empty())
        .collect();
    if audiences.is_empty() {
        bail!("oauth.audiences must contain at least one audience");
    }
    audiences.sort();
    audiences.dedup();

    let mut clients: Vec<CompiledOAuthClient> = config
        .clients
        .iter()
        .map(|client| CompiledOAuthClient {
            client_id: client.client_id.trim().to_string(),
            consumer: client.consumer.trim().to_string(),
        })
        .collect();
    clients.sort_by(|left, right| left.client_id.cmp(&right.client_id));
    for pair in clients.windows(2) {
        if pair[0].client_id == pair[1].client_id {
            bail!("duplicate OAuth clientId `{}`", pair[0].client_id);
        }
    }
    if let Some(client) = clients
        .iter()
        .find(|client| client.client_id.is_empty() || client.consumer.is_empty())
    {
        bail!(
            "OAuth client `{}` has an empty clientId or consumer",
            client.client_id
        );
    }

    Ok(Some(CompiledOAuth {
        issuer,
        jwks,
        token_endpoint,
        audiences,
        clients,
    }))
}

async fn fetch_discovery(issuer: &str, ca_file: Option<&Path>) -> Result<Discovery> {
    let url = format!(
        "{}/.well-known/openid-configuration",
        issuer.trim_end_matches('/')
    );
    let mut builder = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none());
    if let Some(ca_file) = ca_file {
        let pem = fs::read(ca_file).with_context(|| format!("reading {}", ca_file.display()))?;
        for cert in reqwest::Certificate::from_pem_bundle(&pem).context("parsing discovery CA")? {
            builder = builder.add_root_certificate(cert);
        }
    }
    let client = builder.build().context("building OIDC discovery client")?;
    client
        .get(&url)
        .send()
        .await
        .with_context(|| format!("fetching {url}"))?
        .error_for_status()
        .with_context(|| format!("fetching {url}"))?
        .json::<Discovery>()
        .await
        .with_context(|| format!("parsing {url}"))
}

fn resolve_credentials(auth: &AuthConfig) -> Result<Vec<CompiledCredential>> {
    let mut credentials = auth.credentials.clone();
    for consumer in &auth.consumers {
        let name = consumer.name.trim();
        if name.is_empty() {
            bail!("consumer name must not be empty");
        }
        for api_key in &consumer.keys {
            let key = api_key.key.trim();
            let (prefix, hash) = parse_api_key(key)?;
            credentials.push(CompiledCredential {
                consumer: name.to_string(),
                prefix,
                hash,
                scopes: api_key.scopes.clone(),
            });
        }
    }

    credentials.sort_by(|left, right| left.prefix.cmp(&right.prefix));
    for pair in credentials.windows(2) {
        if pair[0].prefix == pair[1].prefix {
            bail!("duplicate API key prefix `{}`", pair[0].prefix);
        }
    }
    Ok(credentials)
}

fn parse_api_key(key: &str) -> Result<(String, String)> {
    let parts: Vec<&str> = key.split('_').collect();
    if parts.len() != 4 || parts[0] != "pk" || parts[2].is_empty() || parts[3].is_empty() {
        bail!("API key must use the `pk_<environment>_<prefix>_<secret>` format");
    }
    let hash = hex::encode(Sha256::digest(key.as_bytes()));
    Ok((parts[2].to_string(), hash))
}

fn validate_disconnected_policies(
    bundle: &SpecBundle,
    oauth: Option<&CompiledOAuth>,
) -> Result<()> {
    for policy in &bundle.policies {
        if policy.kind != PolicyKind::ConsumerAuth {
            continue;
        }

        let consumers = policy
            .config
            .get("consumers")
            .and_then(|value| value.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let subscriptions = policy
            .config
            .get("subscriptions")
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        if subscriptions && consumers.is_empty() {
            bail!(
                "policy `{}` relies on subscriptions, but disconnected snapshots have no grants; \
                 set subscriptions:false and list consumers explicitly",
                policy.id
            );
        }

        let uses_oauth = policy
            .config
            .get("methods")
            .and_then(|value| value.as_array())
            .is_some_and(|methods| {
                methods
                    .iter()
                    .any(|method| method.as_str() == Some("oauth2"))
            });
        if uses_oauth && oauth.is_none() {
            bail!(
                "policy `{}` uses oauth2, but no OAuth provider is configured",
                policy.id
            );
        }
    }
    Ok(())
}

fn inspect(snapshot_path: &Path) -> Result<()> {
    let bytes =
        fs::read(snapshot_path).with_context(|| format!("reading {}", snapshot_path.display()))?;
    let snapshot = CompiledSnapshot::from_bytes(&bytes)
        .with_context(|| format!("parsing {}", snapshot_path.display()))?;
    if !snapshot.verify() {
        bail!("snapshot failed hash verification");
    }

    let summary = serde_json::json!({
        "gateway": snapshot.gateway,
        "sequence": snapshot.sequence,
        "hash": snapshot.hash,
        "schemaVersion": snapshot.schema_version,
        "routes": snapshot.routes.len(),
        "routeIds": snapshot.routes.iter().map(|route| &route.id).collect::<Vec<_>>(),
        "upstreams": snapshot.upstreams.len(),
        "policies": snapshot.policies.len(),
        "credentials": snapshot.credentials.len(),
        "grants": snapshot.grants.len(),
        "oauth": snapshot.oauth.as_ref().map(|oauth| serde_json::json!({
            "issuer": oauth.issuer,
            "jwks": oauth.jwks,
            "tokenEndpoint": oauth.token_endpoint,
            "audiences": oauth.audiences,
            "clients": oauth.clients,
        })),
    });
    println!("{}", serde_json::to_string_pretty(&summary)?);
    Ok(())
}

fn verify(snapshot_path: &Path, signature: Option<PathBuf>, pubkey: &Path) -> Result<()> {
    let sig_path =
        signature.unwrap_or_else(|| PathBuf::from(format!("{}.sig", snapshot_path.display())));
    let bytes = verify_signature(snapshot_path, &sig_path, pubkey)?;
    let snapshot = CompiledSnapshot::from_bytes(&bytes)
        .with_context(|| format!("parsing {}", snapshot_path.display()))?;
    if !snapshot.verify() {
        bail!("snapshot failed hash verification");
    }
    println!(
        "verified gateway={} sequence={} hash={}",
        snapshot.gateway, snapshot.sequence, snapshot.hash
    );
    Ok(())
}

fn verify_signature(snapshot_path: &Path, sig_path: &Path, pubkey_path: &Path) -> Result<Vec<u8>> {
    let bytes =
        fs::read(snapshot_path).with_context(|| format!("reading {}", snapshot_path.display()))?;
    let signature = STANDARD
        .decode(
            fs::read_to_string(sig_path)
                .with_context(|| format!("reading {}", sig_path.display()))?
                .trim(),
        )
        .context("decoding snapshot signature")?;
    let keys = read_public_keys(pubkey_path)?;
    let signature = Signature::from_slice(&signature).context("invalid Ed25519 signature")?;
    let message = signing_message(&bytes);

    if keys
        .iter()
        .any(|key| key.verify_strict(&message, &signature).is_ok())
    {
        Ok(bytes)
    } else {
        bail!("snapshot signature does not match any trusted key");
    }
}

fn read_public_keys(path: &Path) -> Result<Vec<VerifyingKey>> {
    let raw = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let mut keys = Vec::new();
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        for token in line.split_whitespace() {
            let public = STANDARD
                .decode(token)
                .context("decoding snapshot public key")?;
            let public: [u8; 32] = public
                .try_into()
                .map_err(|_| anyhow!("public key must be 32 bytes"))?;
            keys.push(VerifyingKey::from_bytes(&public).context("invalid Ed25519 public key")?);
        }
    }
    if keys.is_empty() {
        bail!("no public keys found in {}", path.display());
    }
    Ok(keys)
}

fn signing_message(snapshot: &[u8]) -> Vec<u8> {
    let mut message = Vec::with_capacity(SNAPSHOT_SIGNING_CONTEXT.len() + snapshot.len());
    message.extend_from_slice(SNAPSHOT_SIGNING_CONTEXT);
    message.extend_from_slice(snapshot);
    message
}

fn read_signing_key(path: &Path) -> Result<SigningKey> {
    let raw = STANDARD
        .decode(
            fs::read_to_string(path)
                .with_context(|| format!("reading {}", path.display()))?
                .trim(),
        )
        .context("decoding signing key")?;
    let secret: [u8; 32] = raw
        .try_into()
        .map_err(|_| anyhow!("signing key must be 32 bytes"))?;
    Ok(SigningKey::from_bytes(&secret))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    let temp = path.with_extension("tmp");
    fs::write(&temp, bytes).with_context(|| format!("writing {}", temp.display()))?;
    let file = fs::OpenOptions::new()
        .read(true)
        .open(&temp)
        .with_context(|| format!("opening {}", temp.display()))?;
    file.sync_all()
        .with_context(|| format!("syncing {}", temp.display()))?;
    fs::rename(&temp, path)
        .with_context(|| format!("renaming {} to {}", temp.display(), path.display()))?;
    // fsync the directory entry so the rename survives a crash.
    if let Some(parent) = path.parent() {
        if let Ok(dir) = fs::File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    Ok(())
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .with_context(|| format!("writing {}", path.display()))?;
    file.write_all(bytes)
        .with_context(|| format!("writing {}", path.display()))?;
    file.sync_all()
        .with_context(|| format!("syncing {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .with_context(|| format!("securing {}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pgwctl-{name}-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn api_key_requires_the_documented_shape() {
        let (prefix, hash) = parse_api_key("pk_live_abcd_secret").unwrap();
        assert_eq!(prefix, "abcd");
        assert_eq!(hash, hex::encode(Sha256::digest(b"pk_live_abcd_secret")));

        for invalid in [
            "abcd",
            "pk_live_abcd",
            "pk_live__secret",
            "pk_live_abcd_",
            "xx_live_abcd_secret",
            "pk_live_abcd_secret_extra",
        ] {
            assert!(
                parse_api_key(invalid).is_err(),
                "{invalid} should be rejected"
            );
        }
    }

    #[test]
    fn signing_message_is_domain_separated() {
        let message = signing_message(b"snapshot");
        assert!(message.starts_with(SNAPSHOT_SIGNING_CONTEXT));
        assert_eq!(&message[SNAPSHOT_SIGNING_CONTEXT.len()..], b"snapshot");
    }

    #[test]
    fn signature_round_trips_and_detects_tampering() {
        let dir = temp_dir("signature");
        let snapshot = dir.join("snapshot.json");
        let signature = dir.join("snapshot.json.sig");
        let public = dir.join("pgwctl.pub");
        fs::write(&snapshot, b"{\"hello\":\"world\"}").unwrap();

        let signing = SigningKey::from_bytes(&[7u8; 32]);
        fs::write(
            &signature,
            STANDARD.encode(
                signing
                    .sign(&signing_message(b"{\"hello\":\"world\"}"))
                    .to_bytes(),
            ),
        )
        .unwrap();
        fs::write(&public, STANDARD.encode(signing.verifying_key().to_bytes())).unwrap();

        verify_signature(&snapshot, &signature, &public).unwrap();

        fs::write(&snapshot, b"{\"hello\":\"tampered\"}").unwrap();
        assert!(verify_signature(&snapshot, &signature, &public).is_err());

        let _ = fs::remove_dir_all(&dir);
    }
}
