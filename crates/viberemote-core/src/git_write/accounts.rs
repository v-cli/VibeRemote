//! VR-owned account metadata and deterministic per-Pair, per-direction routing.
use super::*;
use serde_json::{json, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RouteDirection {
    Fetch,
    Push,
}
impl RouteDirection {
    fn key(self) -> &'static str {
        match self {
            Self::Fetch => "fetch",
            Self::Push => "push",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AccountSaveMode {
    Add,
    Update,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Account {
    pub alias: String,
    pub login: String,
    pub github_id: u64,
    pub gh_path: PathBuf,
    pub revision: String,
}
impl Account {
    pub(super) fn verify(&self) -> Result<github::Token> {
        let token = github::Token::load(&self.gh_path, &self.login)?;
        token.verify(self.github_id)?;
        Ok(token)
    }
    fn public_summary(&self) -> Value {
        json!({"provider":"github","host":"github.com","alias":self.alias,"login":self.login,"githubId":self.github_id})
    }
    fn summary(&self) -> Value {
        let mut view = self.public_summary();
        view["ghPath"] = json!(self.gh_path);
        view
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Author {
    pub id: String,
    pub name: String,
    pub email: String,
}
pub(super) fn valid_author(name: &str, email: &str) -> bool {
    !name.trim().is_empty()
        && name.len() <= 256
        && !name.chars().any(|c| c.is_control() || "<>".contains(c))
        && email.split_once('@').is_some_and(|(local, host)| {
            !local.is_empty() && !host.is_empty() && !host.contains('@')
        })
        && email.len() <= 256
        && !email
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || "<>".contains(c))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Route {
    pub id: String,
    pub pair_id: String,
    pub remote: String,
    pub direction: RouteDirection,
    pub account: String,
    pub github_id: u64,
    pub owner: String,
    pub repository: String,
    pub endpoint_hash: String,
    pub git_root: PathBuf,
    pub git_dir_identity: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ManagedRoute {
    pub route: Route,
    pub account: Account,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Registry {
    schema_version: u32,
    pub authors: BTreeMap<String, Author>,
    accounts: BTreeMap<String, Account>,
    routes: Vec<Route>,
}
impl Registry {
    pub fn load(store: &Store) -> Result<Self> {
        let registry: Self = io::read_json(&Self::path(store))?.unwrap_or_else(|| Self {
            schema_version: 1,
            authors: BTreeMap::new(),
            accounts: BTreeMap::new(),
            routes: Vec::new(),
        });
        let mut routes = BTreeSet::new();
        if registry.schema_version != 1
            || registry.routes.iter().any(|r| {
                !routes.insert((&r.pair_id, &r.remote, r.direction.key()))
                    || !registry
                        .accounts
                        .get(&r.account)
                        .is_some_and(|a| a.github_id == r.github_id)
                    || crate::model::validate_name(&r.remote).is_err()
                    || io::validate_id(&r.id).is_err()
            })
            || registry.accounts.iter().any(|(key, a)| {
                key != &a.alias
                    || crate::model::validate_name(key).is_err()
                    || !github::valid_login(&a.login)
                    || a.github_id == 0
                    || !a.gh_path.is_absolute()
            })
            || registry
                .authors
                .values()
                .any(|a| !valid_author(&a.name, &a.email))
        {
            return Err(Error::new(
                ErrorCode::InvalidState,
                "Invalid Git account registry; inspect state before making changes",
            ));
        }
        Ok(registry)
    }
    fn path(store: &Store) -> PathBuf {
        store.root().join("git-accounts.json")
    }
    fn save(&self, store: &Store) -> Result<()> {
        io::save_json(&Self::path(store), self)
    }
    fn account(&self, alias: &str) -> Result<&Account> {
        self.accounts.get(alias).ok_or_else(|| {
            Error::new(
                ErrorCode::NotFound,
                "GitHub account alias not registered; use `git account add`",
            )
        })
    }
    fn route(&self, pair: &Pair, remote: &str, direction: RouteDirection) -> Option<&Route> {
        self.routes
            .iter()
            .find(|r| r.pair_id == pair.id && r.remote == remote && r.direction == direction)
    }
    pub fn resolve(
        &self,
        pair: &Pair,
        remote: &str,
        direction: RouteDirection,
        url: &str,
        reference: &str,
    ) -> Result<Option<ManagedRoute>> {
        let route = self.route(pair, remote, direction);
        if !github::is_github(url) {
            if route.is_some() {
                return Err(Error::blocked("Managed route endpoint changed; review and explicitly rebind or unbind before planning"));
            }
            return Ok(None);
        }
        if github::repository(url).is_none() {
            return Err(Error::blocked(
                "GitHub account routing requires an exact https://github.com/OWNER/REPO[.git] URL",
            ));
        }
        let route = route.ok_or_else(|| Error::blocked("GitHub HTTPS requires an account binding; use `git identity-bind --account` (legacy labels cannot select an account)"))?;
        if !route_matches(
            route,
            pair,
            url,
            &io::root_identity(&pair.git_root.join(".git"))?,
        ) || (!reference.is_empty() && reference != route.account)
        {
            return Err(Error::blocked(
                "GitHub account binding is stale or mismatched; review and explicitly rebind",
            ));
        }
        let account = self.account(&route.account)?.clone();
        let (_, values) = git::local_config(&pair.git_root)?;
        github::reject_transport_overrides(&values, remote)?;
        Ok(Some(ManagedRoute {
            route: route.clone(),
            account,
        }))
    }
}

pub(super) fn endpoint_hash(url: &str) -> String {
    blake3::hash(url.as_bytes()).to_hex().to_string()
}
fn route_matches(route: &Route, pair: &Pair, url: &str, git_dir: &str) -> bool {
    route.endpoint_hash == endpoint_hash(url)
        && route.git_root == pair.git_root
        && route.git_dir_identity == git_dir
}
fn approved_endpoint(route: &Route) -> Value {
    json!({"host":"github.com","owner":route.owner,"repository":route.repository,"hash":route.endpoint_hash})
}
pub(super) fn endpoint_for(
    values: &BTreeMap<String, Vec<String>>,
    remote: &str,
    direction: RouteDirection,
) -> Result<String> {
    let url = git::single(values, &format!("remote.{remote}.url"))?
        .ok_or_else(|| Error::new(ErrorCode::NotFound, "Unknown remote"))?;
    if direction == RouteDirection::Push {
        return Ok(git::single(values, &format!("remote.{remote}.pushurl"))?.unwrap_or(url));
    }
    Ok(url)
}

impl Service {
    fn with_account_edit<T>(&self, f: impl FnOnce(&mut Registry) -> Result<T>) -> Result<T> {
        git::require_supported()?;
        let coordinator = Coordinator::acquire(&self.store)?;
        coordinator.require_clear()?;
        let _lock = self.store.lock()?;
        let mut registry = Registry::load(&self.store)?;
        let result = f(&mut registry)?;
        registry.save(&self.store)?;
        Ok(result)
    }

    pub fn git_account_add(
        &self,
        alias: &str,
        login: &str,
        gh_path: Option<&Path>,
    ) -> Result<Value> {
        self.with_account_edit(|registry| {
            crate::model::validate_name(alias)?;
            if registry.accounts.contains_key(alias) {
                return Err(Error::new(
                    ErrorCode::AlreadyExists,
                    "Account alias already exists; use `git account update`",
                ));
            }
            let gh_path = github::gh_path(gh_path.unwrap_or_else(|| Path::new("/usr/bin/gh")))?;
            let account = verified_account(alias, login, gh_path, None)?;
            let result = account.summary();
            registry.accounts.insert(alias.into(), account);
            Ok(result)
        })
    }

    pub fn git_account_update(
        &self,
        alias: &str,
        login: Option<&str>,
        gh_path: Option<&Path>,
    ) -> Result<Value> {
        if login.is_none() && gh_path.is_none() {
            return Err(Error::invalid(
                "Supply --login or --gh-path to update the selected account",
            ));
        }
        self.with_account_edit(|registry| {
            let previous = registry.account(alias)?;
            let gh_path = github::gh_path(gh_path.unwrap_or(&previous.gh_path))?;
            let account = verified_account(
                alias,
                login.unwrap_or(&previous.login),
                gh_path,
                Some(previous.github_id),
            )?;
            let result = account.summary();
            if account.login != previous.login || account.gh_path != previous.gh_path {
                registry.accounts.insert(alias.into(), account);
            }
            Ok(result)
        })
    }

    pub fn git_account_save_preview(
        &self,
        alias: &str,
        mode: AccountSaveMode,
        login: &str,
        gh_path: &Path,
    ) -> Result<Value> {
        git::require_supported()?;
        let coordinator = Coordinator::acquire(&self.store)?;
        coordinator.require_clear()?;
        let _lock = self.store.lock()?;
        self.account_save_review(&Registry::load(&self.store)?, alias, mode, login, gh_path)
    }

    fn account_save_review(
        &self,
        registry: &Registry,
        alias: &str,
        mode: AccountSaveMode,
        login: &str,
        gh_path: &Path,
    ) -> Result<Value> {
        crate::model::validate_name(alias)?;
        if !github::valid_login(login)
            || !gh_path.is_absolute()
            || github::gh_path(gh_path)? != gh_path
        {
            return Err(Error::invalid(
                "Specify a valid GitHub login and an exact native gh path",
            ));
        }
        let before = match mode {
            AccountSaveMode::Add if registry.accounts.contains_key(alias) => {
                return Err(Error::new(
                    ErrorCode::AlreadyExists,
                    "Account alias is already registered",
                ))
            }
            AccountSaveMode::Add => None,
            AccountSaveMode::Update => Some(registry.account(alias)?),
        };
        let state = self.store.load()?;
        let references = registry.routes.iter().filter(|route| route.account == alias).map(|route| {
            let name = state.pairs.iter().find(|pair| pair.id == route.pair_id).map(|pair| &pair.name);
            json!({"pairId":route.pair_id,"pairName":name,"remote":route.remote,"direction":route.direction})
        }).collect::<Vec<_>>();
        let bytes = serde_json::to_vec(&(
            self.store.root(),
            state.revision,
            registry,
            mode,
            alias,
            login,
            gh_path,
        ))
        .map_err(|_| {
            Error::new(
                ErrorCode::InvalidState,
                "Could not encode account save review",
            )
        })?;
        let token = blake3::Hasher::new_derive_key("viberemote reviewed account save v1")
            .update(&bytes)
            .finalize()
            .to_hex()
            .to_string();
        Ok(
            json!({"alias":alias,"mode":mode,"login":login,"before":before.map(Account::public_summary),"references":references,
            "sourceMatches":before.is_some_and(|a| a.gh_path == gh_path),"reviewToken":token,"onlineChecked":false,"requiresOnlineVerification":true}),
        )
    }

    pub fn git_account_save_reviewed(
        &self,
        alias: &str,
        mode: AccountSaveMode,
        login: &str,
        gh_path: &Path,
        expected: &str,
    ) -> Result<Value> {
        git::require_supported()?;
        let coordinator = Coordinator::acquire(&self.store)?;
        coordinator.require_clear()?;
        let _lock = self.store.lock()?;
        let mut registry = Registry::load(&self.store)?;
        let review = self.account_save_review(&registry, alias, mode, login, gh_path)?;
        if review["reviewToken"].as_str() != Some(expected) {
            return Err(io::stale());
        }
        let previous = registry.accounts.get(alias);
        let account = verified_account(
            alias,
            login,
            gh_path.to_path_buf(),
            previous.map(|a| a.github_id),
        )?;
        if mode == AccountSaveMode::Add
            && registry
                .accounts
                .values()
                .any(|a| a.github_id == account.github_id)
        {
            return Err(Error::blocked(
                "This GitHub subject is already registered; use the existing account",
            ));
        }
        if Registry::load(&self.store)? != registry
            || self.account_save_review(&registry, alias, mode, login, gh_path)?["reviewToken"]
                .as_str()
                != Some(expected)
        {
            return Err(io::stale());
        }
        let changed =
            previous.is_none_or(|a| a.login != account.login || a.gh_path != account.gh_path);
        let receipt = json!({"account":account.public_summary(),"mode":mode,"changed":changed,"references":review["references"],
            "authenticationVerified":true,"repositoryPermissionsChecked":false});
        if changed {
            registry.accounts.insert(alias.into(), account);
            registry.save(&self.store)?;
        }
        Ok(receipt)
    }

    pub fn git_account_remove(&self, alias: &str) -> Result<Value> {
        self.git_account_remove_reviewed(alias, None)
    }

    pub fn git_account_remove_preview(&self, alias: &str) -> Result<Value> {
        git::require_supported()?;
        let coordinator = Coordinator::acquire(&self.store)?;
        coordinator.require_clear()?;
        let _lock = self.store.lock()?;
        self.account_remove_review(alias, &Registry::load(&self.store)?)
    }

    fn account_remove_review(&self, alias: &str, registry: &Registry) -> Result<Value> {
        let account = registry.account(alias)?;
        let state = self.store.load()?;
        // Include every recorded reference, including routes to missing Remotes or Pairs.
        let references = registry
            .routes
            .iter()
            .filter(|r| r.account == alias)
            .count();
        let coverage = self.git_identity_list(false)?;
        let unavailable = coverage["unavailableCount"]
            .as_u64()
            .ok_or_else(|| Error::new(ErrorCode::InvalidState, "Invalid local route coverage"))?;
        if self.store.load()?.revision != state.revision
            || Registry::load(&self.store)? != *registry
        {
            return Err(io::stale());
        }
        let coverage_complete = unavailable == 0;
        let token = if coverage_complete && references == 0 {
            let bytes = serde_json::to_vec(&(self.store.root(), state.revision, registry, alias))
                .map_err(|_| {
                Error::new(
                    ErrorCode::InvalidState,
                    "Could not encode account removal review",
                )
            })?;
            Some(
                blake3::Hasher::new_derive_key("viberemote account removal review v1")
                    .update(&bytes)
                    .finalize()
                    .to_hex()
                    .to_string(),
            )
        } else {
            None
        };
        Ok(json!({"account":account.public_summary(),
            "referenceCount":references,"coverageComplete":coverage_complete,"unavailableCount":unavailable,"reviewToken":token,"onlineChecked":false}))
    }

    pub fn git_account_remove_reviewed(
        &self,
        alias: &str,
        expected: Option<&str>,
    ) -> Result<Value> {
        self.with_account_edit(|registry| {
            if let Some(expected) = expected {
                let review = self.account_remove_review(alias, registry)?;
                if review["reviewToken"].as_str() != Some(expected) {
                    return Err(io::stale());
                }
            } else {
                let state = self.store.load()?;
                if registry.routes.iter().any(|r| r.account == alias && state.pairs.iter().any(|p| p.id == r.pair_id)) {
                    return Err(Error::blocked("Account is still bound to at least one Pair; unbind or rebind those routes first"));
                }
                registry.routes.retain(|r| r.account != alias);
            }
            let account = registry.accounts.remove(alias).ok_or_else(|| Error::new(ErrorCode::NotFound, "GitHub account alias not registered"))?;
            Ok(account.summary())
        })
    }

    pub fn git_accounts(&self) -> Result<Value> {
        git::require_supported()?;
        let registry = Registry::load(&self.store)?;
        Ok(
            json!({"accounts":registry.accounts.values().map(Account::summary).collect::<Vec<_>>() }),
        )
    }

    pub fn git_account_show(&self, alias: &str) -> Result<Value> {
        git::require_supported()?;
        let registry = Registry::load(&self.store)?;
        let state = self.store.load()?;
        let bindings: Vec<_> = registry.routes.iter().filter(|r| r.account == alias).filter_map(|route| {
            let pair = state.pairs.iter().find(|p| p.id == route.pair_id)?;
            Some(json!({"pair":pair,"remote":route.remote,"direction":route.direction,"approvedEndpoint":approved_endpoint(route)}))
        }).collect();
        Ok(
            json!({"account":registry.account(alias)?.summary(),"bindings":bindings,"onlineChecked":false}),
        )
    }

    pub fn git_author_find(&self, email: &str) -> Result<Value> {
        git::require_supported()?;
        let registry = Registry::load(&self.store)?;
        let state = self.store.load()?;
        let matches: Vec<_> = state
            .pairs
            .iter()
            .filter_map(|pair| {
                let author = registry.authors.get(&pair.id)?.clone();
                author
                    .email
                    .eq_ignore_ascii_case(email)
                    .then(|| json!({"pair":pair,"author":author}))
            })
            .collect();
        Ok(json!({"matches":matches}))
    }

    pub fn git_author_review(
        &self,
        selector: &str,
        proposed: Option<(&str, &str)>,
    ) -> Result<Value> {
        git::require_supported()?;
        let coordinator = Coordinator::acquire(&self.store)?;
        coordinator.require_clear()?;
        let _lock = self.store.lock()?;
        let state = self.store.load()?;
        self.author_review(
            state.pair(selector)?,
            &Registry::load(&self.store)?,
            proposed,
        )
    }

    fn author_review(
        &self,
        pair: &Pair,
        registry: &Registry,
        proposed: Option<(&str, &str)>,
    ) -> Result<Value> {
        if proposed.is_some_and(|(name, email)| !valid_author(name, email)) {
            return Err(Error::invalid("Supply a valid Git author name and email"));
        }
        crate::paths::validate_pair_roots(&pair.private_root, &pair.git_root, self.store.root())?;
        let identity = git::identity(pair)?;
        let roots = [
            io::root_identity(&pair.private_root)?,
            io::root_identity(&pair.git_root)?,
            io::root_identity(&pair.git_root.join(".git"))?,
        ];
        let current = registry.authors.get(&pair.id);
        let changed = current.map(|a| (a.name.as_str(), a.email.as_str())) != proposed;
        let token = if changed {
            let bytes = serde_json::to_vec(&(
                self.store.root(),
                pair,
                roots,
                identity.local_config_hash,
                current,
                proposed,
            ))
            .map_err(|_| Error::new(ErrorCode::InvalidState, "Could not encode author review"))?;
            Some(
                blake3::Hasher::new_derive_key("viberemote author review v1")
                    .update(&bytes)
                    .finalize()
                    .to_hex()
                    .to_string(),
            )
        } else {
            None
        };
        Ok(
            json!({"pair":pair,"repositoryLocal":{"name":identity.local_author_name,"email":identity.local_author_email},"binding":current,"proposed":proposed.map(|(name,email)|json!({"name":name,"email":email})),"changed":changed,"reviewToken":token,"onlineChecked":false}),
        )
    }

    fn check_author_review(
        &self,
        pair: &Pair,
        registry: &Registry,
        proposed: Option<(&str, &str)>,
        expected: Option<&str>,
    ) -> Result<()> {
        if let Some(expected) = expected {
            if self.author_review(pair, registry, proposed)?["reviewToken"].as_str()
                != Some(expected)
            {
                return Err(io::stale());
            }
        }
        Ok(())
    }

    pub fn git_author_bind(&self, selector: &str, name: &str, email: &str) -> Result<Author> {
        self.git_author_bind_reviewed(selector, name, email, None)
    }

    pub fn git_author_bind_reviewed(
        &self,
        selector: &str,
        name: &str,
        email: &str,
        expected: Option<&str>,
    ) -> Result<Author> {
        if !valid_author(name, email) {
            return Err(Error::invalid("Supply a valid Git author name and email"));
        }
        self.with_account_edit(|registry| {
            let state = self.store.load()?;
            let pair = state.pair(selector)?;
            self.check_author_review(pair, registry, Some((name, email)), expected)?;
            let author = Author {
                id: new_id(),
                name: name.into(),
                email: email.into(),
            };
            registry.authors.insert(pair.id.clone(), author.clone());
            Ok(author)
        })
    }

    pub fn git_author_unbind(&self, selector: &str) -> Result<Author> {
        self.git_author_unbind_reviewed(selector, None)
    }

    pub fn git_author_unbind_reviewed(
        &self,
        selector: &str,
        expected: Option<&str>,
    ) -> Result<Author> {
        self.with_account_edit(|registry| {
            let state = self.store.load()?;
            let pair = state.pair(selector)?;
            self.check_author_review(pair, registry, None, expected)?;
            registry
                .authors
                .remove(&pair.id)
                .ok_or_else(|| Error::new(ErrorCode::NotFound, "No bound author for this Pair"))
        })
    }

    /// Offline review of one existing Remote and one explicit direction.
    pub fn git_route_preview(
        &self,
        selector: &str,
        remote: &str,
        direction: RouteDirection,
        account: Option<&str>,
    ) -> Result<Value> {
        git::require_supported()?;
        let coordinator = Coordinator::acquire(&self.store)?;
        coordinator.require_clear()?;
        let _lock = self.store.lock()?;
        let (pair, _) = self.git_context(selector)?;
        self.route_preview(
            &Registry::load(&self.store)?,
            &pair,
            remote,
            direction,
            account,
        )
        .map(|(report, _, _)| report)
    }

    fn route_preview(
        &self,
        registry: &Registry,
        pair: &Pair,
        remote: &str,
        direction: RouteDirection,
        account: Option<&str>,
    ) -> Result<(Value, String, String)> {
        crate::model::validate_name(remote)?;
        let (config, values) = git::local_config(&pair.git_root)?;
        let git_dir = io::root_identity(&pair.git_root.join(".git"))?;
        let url = endpoint_for(&values, remote, direction)?;
        let proposed = account
            .map(|alias| -> Result<&Account> {
                crate::model::validate_name(alias)?;
                github::reject_transport_overrides(&values, remote)?;
                if github::repository(&url).is_none() {
                    return Err(Error::blocked(
                        "Selected direction is not an exact GitHub.com HTTPS repository URL",
                    ));
                }
                registry.account(alias)
            })
            .transpose()?;
        let mut before = self.account_report(pair, Some(remote), registry, &mut None)?;
        let current = &before["remotes"][0][direction.key()];
        let changed = match proposed {
            Some(proposed) => {
                current["status"] != "bound" || current["account"]["alias"] != proposed.alias
            }
            None => registry.route(pair, remote, direction).is_some(),
        };
        if git::local_config(&pair.git_root)?.0 != config
            || io::root_identity(&pair.git_root.join(".git"))? != git_dir
        {
            return Err(io::stale());
        }
        let token = if changed {
            let bytes = serde_json::to_vec(&(
                self.store.root(),
                pair,
                &git_dir,
                &config,
                registry,
                remote,
                direction,
                account,
            ))
            .map_err(|_| Error::new(ErrorCode::InvalidState, "Could not encode route review"))?;
            Some(
                blake3::Hasher::new_derive_key("viberemote one direction route review v1")
                    .update(&bytes)
                    .finalize()
                    .to_hex()
                    .to_string(),
            )
        } else {
            None
        };
        for key in ["fetch", "push"] {
            if let Some(account) = before["remotes"][0][key]["account"].as_object_mut() {
                account.remove("ghPath");
            }
        }
        let proposed = proposed.map(|account| json!({"alias":account.alias,"login":account.login,"subject":account.github_id.to_string()}));
        Ok((
            json!({"before":before,"remote":remote,"direction":direction,"proposed":proposed,"changed":changed,
            "requiresOnlineVerification":account.is_some()&&changed,"reviewToken":token,"permissionsChecked":false}),
            config,
            git_dir,
        ))
    }

    pub fn git_account_bind(
        &self,
        selector: &str,
        remote: &str,
        alias: &str,
        directions: &[RouteDirection],
    ) -> Result<Value> {
        self.git_account_bind_reviewed(selector, remote, alias, directions, None)
    }

    pub fn git_account_bind_reviewed(
        &self,
        selector: &str,
        remote: &str,
        alias: &str,
        directions: &[RouteDirection],
        expected: Option<&str>,
    ) -> Result<Value> {
        self.git_account_bind_guarded(selector, remote, alias, directions, expected, None)
    }

    pub fn git_account_bind_guarded(
        &self,
        selector: &str,
        remote: &str,
        alias: &str,
        directions: &[RouteDirection],
        expected: Option<&str>,
        expected_gh_path: Option<&Path>,
    ) -> Result<Value> {
        if expected_gh_path.is_some() && expected.is_none() {
            return Err(Error::invalid(
                "Checking the approved gh path requires a reviewed binding",
            ));
        }
        self.with_account_edit(|registry| {
            crate::model::validate_name(remote)?;
            let (pair, _) = self.git_context(selector)?;
            metadata(&pair.git_root)?;
            let (config_hash, values) = git::local_config(&pair.git_root)?;
            github::reject_transport_overrides(&values, remote)?;
            let git_dir = io::root_identity(&pair.git_root.join(".git"))?;
            if let Some(expected) = expected {
                let [direction] = directions else { return Err(Error::invalid("Reviewed binding requires exactly one direction")); };
                let (review, reviewed_config, reviewed_dir) = self.route_preview(registry,&pair,remote,*direction,Some(alias))?;
                if review["reviewToken"].as_str()!=Some(expected)||reviewed_config!=config_hash||reviewed_dir!=git_dir {return Err(io::stale());}
            }
            let account = registry.account(alias)?.clone();
            if expected_gh_path.is_some_and(|path| path != account.gh_path) {
                return Err(Error::blocked("The reviewed account does not use the approved native gh path. No credential was read."));
            }
            let bindings = [RouteDirection::Fetch, RouteDirection::Push].into_iter()
                .filter(|d| directions.contains(d))
                .map(|direction| {
                    let url = endpoint_for(&values, remote, direction)?;
                    let (owner, repository) = github::repository(&url).ok_or_else(|| Error::blocked(
                        "Selected direction is not an exact GitHub.com HTTPS repository URL; check fetch/push URLs",
                    ))?;
                    Ok(Route {
                        id: new_id(), pair_id: pair.id.clone(), remote: remote.into(), direction,
                        account: account.alias.clone(), github_id: account.github_id,
                        owner: owner.into(), repository: repository.into(), endpoint_hash: endpoint_hash(&url),
                        git_root: pair.git_root.clone(), git_dir_identity: git_dir.clone(),
                    })
                }).collect::<Result<Vec<_>>>()?;
            if bindings.is_empty() { return Err(Error::invalid("Select at least one route direction")); }
            let token = github::Token::load(&account.gh_path, &account.login)?;
            let verified = token.verify(account.github_id)?;
            if git::local_config(&pair.git_root)?.0 != config_hash || io::root_identity(&pair.git_root.join(".git"))? != git_dir {
                return Err(io::stale());
            }
            registry.routes.retain(|r| !(r.pair_id == pair.id && r.remote == remote && directions.contains(&r.direction)));
            registry.routes.extend(bindings.iter().cloned());
            Ok(json!({"bindings":bindings,"account":account.summary(),"authenticatedLogin":verified.login,"authenticationVerified":true,"repositoryPermissionsChecked":false}))
        })
    }

    pub fn git_account_unbind(
        &self,
        selector: &str,
        remote: &str,
        directions: &[RouteDirection],
    ) -> Result<Value> {
        self.git_account_unbind_reviewed(selector, remote, directions, None)
    }

    pub fn git_account_unbind_reviewed(
        &self,
        selector: &str,
        remote: &str,
        directions: &[RouteDirection],
        expected: Option<&str>,
    ) -> Result<Value> {
        self.with_account_edit(|registry| {
            crate::model::validate_name(remote)?;
            let state = self.store.load()?;
            let pair = state.pair(selector)?;
            if let Some(expected) = expected {
                let [direction] = directions else {
                    return Err(Error::invalid(
                        "Reviewed unbinding requires exactly one direction",
                    ));
                };
                let (report, _, _) =
                    self.route_preview(registry, pair, remote, *direction, None)?;
                if report["reviewToken"].as_str() != Some(expected) {
                    return Err(io::stale());
                }
            }
            let before = registry.routes.len();
            registry.routes.retain(|r| {
                !(r.pair_id == pair.id && r.remote == remote && directions.contains(&r.direction))
            });
            let removed = before - registry.routes.len();
            if removed == 0 {
                return Err(Error::new(
                    ErrorCode::NotFound,
                    "No managed route for the selected direction",
                ));
            }
            Ok(json!({"removed":removed,"pairId":pair.id,"remote":remote}))
        })
    }

    /// Online read-only diagnosis of exactly one already bound repository target.
    pub fn git_repository_check(
        &self,
        pair_id: &str,
        remote: &str,
        direction: RouteDirection,
        expected_account: &str,
        expected_subject: u64,
        expected_repository: &str,
    ) -> Result<Value> {
        crate::model::validate_name(remote)?;
        crate::model::validate_name(expected_account)?;
        if uuid::Uuid::parse_str(pair_id).is_err()
            || expected_subject == 0
            || github::repository_slug(expected_repository).is_none()
        {
            return Err(Error::invalid(
                "Specify an exact Pair ID, positive GitHub subject and OWNER/REPO",
            ));
        }
        git::require_supported()?;
        let coordinator = Coordinator::acquire(&self.store)?;
        coordinator.require_clear()?;
        let _lock = self.store.lock()?;
        let (pair, _) = self.git_context(pair_id)?;
        if pair.id != pair_id {
            return Err(io::stale());
        }
        let registry = Registry::load(&self.store)?;
        let (config, values) = git::local_config(&pair.git_root)?;
        let git_dir = io::root_identity(&pair.git_root.join(".git"))?;
        let url = endpoint_for(&values, remote, direction)?;
        let (owner, name) = github::repository(&url).ok_or_else(|| {
            Error::blocked("Selected direction is not an exact GitHub.com HTTPS repository URL")
        })?;
        let slug = format!("{owner}/{name}");
        if !slug.eq_ignore_ascii_case(expected_repository) {
            return Err(Error::blocked(
                "Repository target does not match the requested check",
            ));
        }
        let resolved = registry
            .resolve(&pair, remote, direction, &url, expected_account)?
            .ok_or_else(|| Error::blocked("Select a bound GitHub direction"))?;
        if resolved.account.github_id != expected_subject
            || resolved.route.github_id != expected_subject
            || resolved.route.owner != owner
            || resolved.route.repository != name
        {
            return Err(Error::blocked(
                "The bound subject or repository changed; inspect the offline route again",
            ));
        }
        let verify_scope = || -> Result<()> {
            if git::local_config(&pair.git_root)?.0 != config
                || io::root_identity(&pair.git_root.join(".git"))? != git_dir
                || self.store.load()?.pair(pair_id)? != &pair
                || Registry::load(&self.store)? != registry
            {
                return Err(io::stale());
            }
            Ok(())
        };
        verify_scope()?;
        let token = resolved.account.verify()?;
        verify_scope()?;
        let repository = token.repository_metadata(&slug);
        verify_scope()?;
        Ok(
            json!({"pairId":pair.id,"remote":remote,"direction":direction,"bindingId":resolved.route.id,
            "account":expected_account,"subject":expected_subject.to_string(),"authenticationVerified":true,
            "target":{"host":"github.com","owner":owner,"repository":name},"repository":repository,
            "gitTransferAttempted":false,"branchWriteVerified":false}),
        )
    }

    pub fn git_account_check(
        &self,
        selector: &str,
        selected_remote: Option<&str>,
        online: bool,
    ) -> Result<Value> {
        let (pair, _) = self.git_context(selector)?;
        let registry = Registry::load(&self.store)?;
        let mut checks = online.then(BTreeMap::new);
        let report = self.account_report(&pair, selected_remote, &registry, &mut checks)?;
        if (online && Registry::load(&self.store)? != registry)
            || self.store.load()?.pair(&pair.id)? != &pair
        {
            return Err(io::stale());
        }
        Ok(report)
    }

    /// List every registered Pair without changing state. A broken worktree doesn't hide other rows.
    pub fn git_identity_list(&self, online: bool) -> Result<Value> {
        self.git_identity_list_checked(online, false)
    }
    pub fn git_identity_list_checked(&self, online: bool, strict: bool) -> Result<Value> {
        if strict && !online {
            return Err(Error::invalid("--strict requires --online"));
        }
        git::require_supported()?;
        if self.sync_pending()?.is_some() {
            return Err(io::recovery());
        }
        let state = self.store.load()?;
        let registry = Registry::load(&self.store)?;
        let mut checks = online.then(BTreeMap::new);
        let mut pairs: Vec<_> = state.pairs.iter().collect();
        pairs.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        let mut identities = Vec::with_capacity(pairs.len());
        let mut unavailable_count = 0;
        for pair in pairs {
            // Follow the same local config and root policy as a single-Pair inspection.
            let report = (|| {
                git::local_config(&pair.git_root)?;
                paths::validate_pair_roots(&pair.private_root, &pair.git_root, self.store.root())?;
                self.account_report(pair, None, &registry, &mut checks)
            })();
            match report {
                Ok(report) => identities.push(report),
                Err(error) => {
                    unavailable_count += 1;
                    identities.push(json!({"pair":pair,"error":error}));
                }
            }
        }
        if self.sync_pending()?.is_some() {
            return Err(io::recovery());
        }
        if self.store.load()?.revision != state.revision || Registry::load(&self.store)? != registry
        {
            return Err(io::stale());
        }
        let mut directions = 0;
        let mut verified = 0;
        let mut missing_remotes = 0;
        let mut orphaned = 0;
        for report in &identities {
            if let Some(remotes) = report["remotes"].as_array() {
                missing_remotes += usize::from(remotes.is_empty());
                for route in remotes {
                    for direction in ["fetch", "push"] {
                        directions += 1;
                        verified +=
                            usize::from(route[direction]["authentication"]["verified"] == true);
                    }
                }
            }
            orphaned += report["orphanedBindings"].as_array().map_or(0, Vec::len);
        }
        let passed = online
            && directions > 0
            && verified == directions
            && missing_remotes == 0
            && orphaned == 0
            && unavailable_count == 0;
        let report = json!({"identities":identities,"onlineRequested":online,"unavailableCount":unavailable_count,
            "verificationSummary":{"directions":directions,"verified":verified,"pairsWithoutRemotes":missing_remotes,"orphanedBindings":orphaned,"allVerified":passed}});
        if strict && !passed {
            let mut error = Error::new(ErrorCode::IdentityVerificationFailed,format!("Verified {verified}/{directions} directions; {missing_remotes} pairs without remotes, {orphaned} orphaned bindings, {unavailable_count} unavailable pairs. Inspect git identity-list --online for details"));
            error.details = Some(Box::new(report));
            return Err(error);
        }
        Ok(report)
    }

    fn account_report(
        &self,
        pair: &Pair,
        selected_remote: Option<&str>,
        registry: &Registry,
        checks: &mut Option<BTreeMap<String, Value>>,
    ) -> Result<Value> {
        let online = checks.is_some();
        let identity = git::identity(pair)?;
        let (config_hash, values) = git::local_config(&pair.git_root)?;
        let git_dir = io::root_identity(&pair.git_root.join(".git"))?;
        let author = registry.authors.get(&pair.id);
        let mut remotes = Vec::new();
        for remote in &identity.remotes {
            if selected_remote.is_some_and(|name| name != remote.name) {
                continue;
            }
            let has_legacy = auth::load_binding(&self.store, pair, &remote.name)?.is_some();
            let mut directions = BTreeMap::new();
            for direction in [RouteDirection::Fetch, RouteDirection::Push] {
                let url = endpoint_for(&values, &remote.name, direction)?;
                let route = registry.route(pair, &remote.name, direction);
                let endpoint = github::repository(&url).map(|(owner, repository)| json!({"host":"github.com","owner":owner,"repository":repository}));
                let account = route.map(|r| registry.account(&r.account)).transpose()?;
                let route_status = match route {
                    Some(r) if !route_matches(r, pair, &url, &git_dir) => "stale",
                    Some(_)
                        if github::reject_transport_overrides(&values, &remote.name).is_err() =>
                    {
                        "configuration-blocked"
                    }
                    Some(_) => "bound",
                    None if github::is_github(&url) && endpoint.is_none() => {
                        "unsupported-github-url"
                    }
                    None if github::is_github(&url) => "unbound",
                    None if has_legacy => "legacy-unverified",
                    None => "unbound",
                };
                let authentication = match (account, route_status, checks.as_mut()) {
                    (Some(account), "bound", Some(checks)) => checks
                        .entry(account.alias.clone())
                        .or_insert_with(|| online_check(account))
                        .clone(),
                    _ => json!({"status":"not-checked","verified":false}),
                };
                directions.insert(direction.key(), json!({"status":route_status,"endpoint":endpoint,
                    "endpointHash":endpoint_hash(&url),"transport":git::transport(&url)?,"bindingId":route.map(|r| &r.id),
                    "approvedEndpoint":route.map(approved_endpoint),"account":account.map(Account::summary),
                    "authentication":authentication,"repositoryPermissionsChecked":false}));
            }
            remotes.push(
                json!({"remote":remote.name,"fetch":directions["fetch"],"push":directions["push"]}),
            );
        }
        let orphaned: Vec<_> = registry
            .routes
            .iter()
            .filter(|route| {
                route.pair_id == pair.id
                    && selected_remote.is_none_or(|name| route.remote == name)
                    && !identity.remotes.iter().any(|r| r.name == route.remote)
            })
            .map(|r| {
                json!({"remote":r.remote,"direction":r.direction,"account":r.account,
            "approvedEndpoint":approved_endpoint(r),"status":"remote-missing"})
            })
            .collect();
        if remotes.is_empty() && orphaned.is_empty() && selected_remote.is_some() {
            return Err(Error::new(ErrorCode::NotFound, "Unknown remote"));
        }
        if identity.local_config_hash != config_hash
            || git::local_config(&pair.git_root)?.0 != config_hash
            || io::root_identity(&pair.git_root.join(".git"))? != git_dir
        {
            return Err(io::stale());
        }
        let author_differs = author.map(|a| {
            identity.local_author_name.as_deref() != Some(&a.name)
                || identity.local_author_email.as_deref() != Some(&a.email)
        });
        Ok(
            json!({"pair":pair,"author":{"binding":author,"repositoryLocal":{"name":identity.local_author_name,"email":identity.local_author_email},
            "differsFromRepositoryLocal":author_differs,"vrCommitSource":if author.is_some(){"binding"}else{"explicit-required"}},
            "onlineRequested":online,"remotes":remotes,"orphanedBindings":orphaned}),
        )
    }

    pub fn git_remote_set(
        &self,
        selector: &str,
        remote: &str,
        direction: RouteDirection,
        url: Option<&str>,
    ) -> Result<Value> {
        git::require_supported()?;
        crate::model::validate_name(remote)?;
        if url.is_some_and(|u| github::repository(u).is_none())
            || (url.is_none() && direction != RouteDirection::Push)
        {
            return Err(Error::invalid(
                "Supply an exact GitHub HTTPS --url, or use --inherit-fetch for the push direction",
            ));
        }
        let coordinator = Coordinator::acquire(&self.store)?;
        coordinator.require_clear()?;
        let _lock = self.store.lock()?;
        let (pair, _) = self.git_context(selector)?;
        metadata(&pair.git_root)?;
        let (_, values) = git::local_config(&pair.git_root)?;
        endpoint_for(&values, remote, direction)?;
        let key = format!(
            "remote.{remote}.{}",
            if direction == RouteDirection::Push {
                "pushurl"
            } else {
                "url"
            }
        );
        if let Some(url) = url {
            runner::run(
                &pair.git_root,
                &["config", "--local", "--replace-all", &key, url],
                &[],
                None,
            )?;
        } else {
            let inherited = endpoint_for(&values, remote, RouteDirection::Fetch)?;
            if github::repository(&inherited).is_none() {
                return Err(Error::invalid(
                    "The inherited fetch URL must be a GitHub HTTPS endpoint",
                ));
            }
            if values.contains_key(&key) {
                runner::run(
                    &pair.git_root,
                    &["config", "--local", "--unset-all", &key],
                    &[],
                    None,
                )?;
            }
        }
        Ok(
            json!({"pairId":pair.id,"remote":remote,"direction":direction,"url":url,"inheritsFetch":url.is_none(),"networkChecked":false,
            "next":"Review git identity-check and rebind stale directions before planning"}),
        )
    }
}

fn verified_account(
    alias: &str,
    login: &str,
    gh_path: PathBuf,
    expected_id: Option<u64>,
) -> Result<Account> {
    let token = github::Token::load(&gh_path, login)?;
    let user = if let Some(id) = expected_id {
        token.verify(id)?
    } else {
        token.user()?
    };
    if !user.login.eq_ignore_ascii_case(login) {
        return Err(Error::blocked(
            "GitHub returned a different login; review the native gh account and requested login",
        ));
    }
    Ok(Account {
        alias: alias.into(),
        login: user.login,
        github_id: user.id,
        gh_path,
        revision: new_id(),
    })
}
fn online_check(account: &Account) -> Value {
    let result =
        github::Token::load(&account.gh_path, &account.login).and_then(|token| token.user());
    match result {
        Ok(user) => {
            json!({"status":if user.id == account.github_id {"verified"} else {"mismatch"},"verified":user.id == account.github_id,"actualLogin":user.login,"actualGithubId":user.id})
        }
        Err(error) => {
            json!({"status":"unverified","verified":false,"errorCode":error.code,"message":error.message})
        }
    }
}
