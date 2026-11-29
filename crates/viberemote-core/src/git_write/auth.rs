//! Persistent approvals contain public references/fingerprints, never credentials.
use super::*;
fn read_public(path: &Path, limit: u64) -> Result<Vec<u8>> {
    io::fingerprint(path)?.ok_or_else(missing)?;
    let mut file =
        fs::File::open(path).map_err(|e| Error::io("Read public authentication reference", &e))?;
    crate::store::read_bounded(&mut file, limit)
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CredentialBinding {
    pub schema_version: u32,
    pub id: String,
    pub pair_id: String,
    pub remote: String,
    pub reference: String,
    pub local_config_hash: String,
    pub fetch_url_hash: String,
    pub push_url_hash: String,
    pub auth_context_hash: String,
    pub allow_external_auth: bool,
    pub ssh_public_key: Option<PathBuf>,
    pub ssh_public_key_fingerprint: Option<Fingerprint>,
    pub ssh_known_hosts: Option<PathBuf>,
    pub ssh_known_hosts_fingerprint: Option<Fingerprint>,
    pub authentication_verified: bool,
}
fn path(store: &Store, pair: &Pair, remote: &str) -> PathBuf {
    store
        .root()
        .join("git-identities")
        .join(&pair.id)
        .join(format!("{remote}.json"))
}
pub(super) fn load_binding(
    store: &Store,
    pair: &Pair,
    remote: &str,
) -> Result<Option<CredentialBinding>> {
    crate::model::validate_name(remote)?;
    io::read_json(&path(store, pair, remote))
}
pub(super) fn context_hash() -> String {
    blake3::hash(
        format!(
            "{:?}:{:?}:{:?}",
            std::env::var_os("HOME"),
            std::env::var_os("PATH"),
            std::env::var_os("SSH_AUTH_SOCK")
        )
        .as_bytes(),
    )
    .to_hex()
    .to_string()
}
fn public_key(path: &Path) -> Result<Fingerprint> {
    if !path.is_absolute() || path.extension().and_then(|s| s.to_str()) != Some("pub") {
        return Err(Error::invalid(
            "SSH requires an absolute public .pub file path, never a private key",
        ));
    }
    let bytes = read_public(path, 64 * 1024)?;
    let text = std::str::from_utf8(&bytes).map_err(|_| Error::invalid("Invalid public key"))?;
    let mut parts = text.split_whitespace();
    if text.lines().count() != 1
        || !matches!(
            parts.next(),
            Some(
                "ssh-ed25519"
                    | "ssh-rsa"
                    | "ecdsa-sha2-nistp256"
                    | "ecdsa-sha2-nistp384"
                    | "ecdsa-sha2-nistp521"
            )
        )
        || !parts.next().is_some_and(|s| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))
        })
    {
        return Err(Error::invalid(
            "Expected one ordinary OpenSSH public key; certificates/private keys are unsupported",
        ));
    }
    io::fingerprint(path)?.ok_or_else(missing)
}
fn public_hosts(path: &Path) -> Result<Fingerprint> {
    if !path.is_absolute() {
        return Err(Error::invalid("SSH known-hosts path must be absolute"));
    }
    let bytes = read_public(path, 1024 * 1024)?;
    if bytes.is_empty()
        || bytes
            .windows(b"PRIVATE KEY".len())
            .any(|w| w == b"PRIVATE KEY")
    {
        return Err(Error::invalid(
            "An explicit nonempty public known-hosts file is required",
        ));
    }
    io::fingerprint(path)?.ok_or_else(missing)
}
pub(super) fn resolve(
    store: &Store,
    pair: &Pair,
    action: &Action,
    identity: &git::Identity,
) -> Result<Option<CredentialBinding>> {
    let Some((remote, _, reference, allow)) = action.endpoint() else {
        return Ok(None);
    };
    let binding: CredentialBinding =
        io::read_json(&path(store, pair, remote))?.ok_or_else(|| {
            Error::blocked(
                "No persistent identity approval for this remote; use git identity-bind first",
            )
        })?;
    let route = identity
        .remotes
        .iter()
        .find(|r| r.name == remote)
        .ok_or_else(|| Error::invalid("Unknown remote"))?;
    if binding.schema_version != 1
        || binding.pair_id != pair.id
        || binding.remote != remote
        || binding.reference != reference
        || binding.local_config_hash != identity.local_config_hash
        || binding.fetch_url_hash != route.fetch_url_hash
        || binding.push_url_hash != route.push_url_hash
        || binding.auth_context_hash != context_hash()
        || binding.authentication_verified
        || (allow && !binding.allow_external_auth)
    {
        return Err(Error::blocked("Persistent identity/route approval is stale or mismatched; review and explicitly rebind"));
    }
    if let Some(path) = &binding.ssh_public_key {
        if Some(public_key(path)?) != binding.ssh_public_key_fingerprint {
            return Err(io::stale());
        }
    }
    if let Some(path) = &binding.ssh_known_hosts {
        if Some(public_hosts(path)?) != binding.ssh_known_hosts_fingerprint {
            return Err(io::stale());
        }
    }
    if (route.fetch_transport == "ssh" || route.push_transport == "ssh")
        && (binding.ssh_public_key.is_none() || binding.ssh_known_hosts.is_none())
    {
        return Err(Error::blocked(
            "SSH requires a pinned public key and explicit pinned known-hosts file",
        ));
    }
    Ok(Some(binding))
}
fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}
pub(super) fn environment(binding: &Option<CredentialBinding>) -> Vec<(String, String)> {
    if let Some(binding) = binding {
        if let (Some(key), Some(hosts)) = (&binding.ssh_public_key, &binding.ssh_known_hosts) {
            return vec![("GIT_SSH_COMMAND".into(),format!("ssh -F /dev/null -oBatchMode=yes -oStrictHostKeyChecking=yes -oGlobalKnownHostsFile=/dev/null -oPasswordAuthentication=no -oKbdInteractiveAuthentication=no -oPreferredAuthentications=publickey -oIdentitiesOnly=yes -o {} -i {}",quote(&format!("UserKnownHostsFile={}",hosts.display())),quote(&key.to_string_lossy())))];
        }
    }
    Vec::new()
}
impl Service {
    pub fn git_identity_bind(
        &self,
        selector: &str,
        remote: &str,
        reference: &str,
        allow_external_auth: bool,
        ssh_public_key: Option<PathBuf>,
        ssh_known_hosts: Option<PathBuf>,
    ) -> Result<CredentialBinding> {
        git::require_supported()?;
        crate::model::validate_name(remote)?;
        crate::model::validate_name(reference)?;
        let coordinator = Coordinator::acquire(&self.store)?;
        coordinator.require_clear()?;
        let _lock = self.store.lock()?;
        let (pair, _) = self.git_context(selector)?;
        metadata(&pair.git_root)?;
        let identity = git::identity(&pair)?;
        let route = identity
            .remotes
            .iter()
            .find(|r| r.name == remote)
            .ok_or_else(|| Error::invalid("Unknown remote"))?;
        let (_, values) = git::local_config(&pair.git_root)?;
        if github::is_github(&accounts::endpoint_for(
            &values,
            remote,
            RouteDirection::Fetch,
        )?) && github::is_github(&accounts::endpoint_for(
            &values,
            remote,
            RouteDirection::Push,
        )?) {
            return Err(Error::blocked("GitHub HTTPS requires a verified account binding; use `git identity-bind --account`"));
        }
        if (route.fetch_transport != "local" || route.push_transport != "local")
            && !allow_external_auth
        {
            return Err(Error::blocked("External authentication must be explicitly approved; this is not proof of the provider account"));
        }
        let ssh = route.fetch_transport == "ssh" || route.push_transport == "ssh";
        if ssh && (ssh_public_key.is_none() || ssh_known_hosts.is_none()) {
            return Err(Error::blocked("SSH binding requires --ssh-public-key and --ssh-known-hosts; only the selected agent key will be offered"));
        }
        if !ssh && (ssh_public_key.is_some() || ssh_known_hosts.is_some()) {
            return Err(Error::invalid("SSH references require an SSH endpoint"));
        }
        let binding = CredentialBinding {
            schema_version: 1,
            id: new_id(),
            pair_id: pair.id.clone(),
            remote: remote.into(),
            reference: reference.into(),
            local_config_hash: identity.local_config_hash,
            fetch_url_hash: route.fetch_url_hash.clone(),
            push_url_hash: route.push_url_hash.clone(),
            auth_context_hash: context_hash(),
            allow_external_auth,
            ssh_public_key_fingerprint: ssh_public_key.as_deref().map(public_key).transpose()?,
            ssh_known_hosts_fingerprint: ssh_known_hosts
                .as_deref()
                .map(public_hosts)
                .transpose()?,
            ssh_public_key,
            ssh_known_hosts,
            authentication_verified: false,
        };
        io::save_json(&path(&self.store, &pair, remote), &binding)?;
        Ok(binding)
    }
    pub fn git_legacy_unbind(&self, selector: &str, remote: &str) -> Result<serde_json::Value> {
        git::require_supported()?;
        crate::model::validate_name(remote)?;
        let coordinator = Coordinator::acquire(&self.store)?;
        coordinator.require_clear()?;
        let _lock = self.store.lock()?;
        let state = self.store.load()?;
        let pair = state.pair(selector)?;
        let binding = load_binding(&self.store, pair, remote)?
            .ok_or_else(|| Error::new(ErrorCode::NotFound, "No legacy approval for this remote"))?;
        if binding.pair_id != pair.id || binding.remote != remote || binding.schema_version != 1 {
            return Err(io::conflict());
        }
        io::remove(&path(&self.store, pair, remote))?;
        Ok(serde_json::json!({"removed":1,"legacy":true,"pairId":pair.id,"remote":remote}))
    }
    pub fn git_identity_bindings(&self, selector: &str) -> Result<Vec<CredentialBinding>> {
        let (pair, _) = self.git_context(selector)?;
        let identity = git::identity(&pair)?;
        let mut bindings = Vec::new();
        for remote in identity.remotes {
            if let Some(binding) = load_binding(&self.store, &pair, &remote.name)? {
                bindings.push(binding);
            }
        }
        Ok(bindings)
    }
}
