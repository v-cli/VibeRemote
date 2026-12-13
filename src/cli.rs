use clap::{ArgGroup, Args, Parser, Subcommand, ValueEnum};
use std::{ffi::OsString, path::PathBuf};

#[derive(Debug, Parser)]
#[command(
    version,
    about = "VibeRemote — CLI-first Private/Git project pairing (Protocol 2.0)",
    before_help = " ",
    after_help = "\
Project and account lookup:
  vr pair list                                      List Private/Git directory pairs.
  vr pair show <pair>                               Show one pair's Private and Git roots.
  vr git identity-list                              List all pairs, commit authors and fetch/push account bindings.
  vr git identity-check <pair> [--remote <name>]     Inspect one pair's author, remote endpoints and bindings.
  vr git account list                               List registered GitHub accounts.
  vr git account show <alias>                       Find the pairs and remotes using an account.
  vr git author-find --email <email>                 Find pairs using a bound commit author email.

  Identity queries are offline by default. Add --online to identity-list or identity-check
  to verify bound GitHub logins (not repository permissions), or --json for structured output.
  vr git identity-list --online --strict            Fail unless all fetch/push directions verify.
  vr git identity-unbind <pair> --remote <name> --legacy --yes   Revoke only a legacy approval.
  vr sync plans --offset 0 --limit 20 --usage       Page saved plans and measure retained bytes (also: vr git plans).
  vr sync prune-plan <id>                           Preview deleting an unused plan (also: vr git prune-plan); --yes confirms.

Set or change bindings (GitHub routing: Linux, GitHub.com HTTPS):
  vr git account add <alias> --login <login>         Register an existing native gh login; add --gh-path if needed.
  vr git author-bind <pair> --name <name> --email <email> --yes
                                                    Set the VR commit author, not the GitHub login.
  vr git identity-bind <pair> --remote <name> --account <alias> --yes
                                                    Bind both fetch and push; use --direction to bind just one.
  vr git identity-unbind / vr git author-unbind     Remove an account or author binding.
  vr git account update / vr git account remove     Edit a login source or remove an unused profile.
  vr git remote-set                                 Change a GitHub endpoint; review and rebind affected routes.
  vr pair rebind                                    Preview replacing a pair's roots; no files are moved.

  Bound accounts are selected automatically on fetch/push Apply. Fetch/pull/push create
  plans; run vr git apply <plan-id> --yes after review. Pull does not implicitly fetch.
  Use vr git -h or vr git account -h for full syntax.

Local sync alpha: Linux and Windows; Git collaboration: Linux only. Deletion propagation remains disabled.
Old snapshot/path-sync commands are disabled; run `vr migration inspect` before migrating."
)]
pub struct Cli {
    /// Emit one Protocol 2.0 JSON envelope.
    #[arg(long, global = true)]
    pub json: bool,
    /// Never prompt (all currently implemented commands are non-interactive).
    #[arg(long, global = true)]
    pub non_interactive: bool,
    /// Output is always plain text; accepted for automation compatibility.
    #[arg(long, global = true)]
    pub no_color: bool,
    #[arg(long, global = true)]
    pub request_id: Option<String>,
    /// Dedicated VR state directory; does not replace the old shared config.
    #[arg(long, global = true)]
    pub state_dir: Option<PathBuf>,
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Discover only the operations this build actually supports.
    Capabilities,
    /// Check official releases or explicitly manage a signed installation.
    Update(UpdateArgs),
    /// Set up a Private/Git pair (Linux). Without arguments, show setup help.
    #[command(
        after_help = "Preview: vr init my-app --private ~/Private/my-app --git ~/Git/my-app\nApply: repeat the reviewed command with --yes. The Git destination must not exist.\nExisting Git worktree: use vr pair add --help instead.\nAfter setup: vr sync plan my-app --direction private-to-git --preview\nInitialization does not copy files, commit, or create a GitHub repository."
    )]
    Init(ProjectInitArgs),
    /// Start with a Private folder: review, initialize a separate Git workspace and pair it (Linux).
    Project {
        #[command(subcommand)]
        command: ProjectCommand,
    },
    /// Manage persistent Private/Git relationships without copying files.
    Pair {
        #[command(subcommand)]
        command: PairCommand,
    },
    /// Manage versioned file selection policies.
    Profile {
        #[command(subcommand)]
        command: ProfileCommand,
    },
    /// Review/apply controlled file synchronization; no Git commit or network writes.
    Sync {
        #[command(subcommand)]
        command: SyncCommand,
    },
    /// Inspect and bind Git identities; review and apply collaboration plans.
    Git {
        #[command(subcommand)]
        command: GitCommand,
    },
    /// Inspect configured roots; does not report sync or remote status yet.
    Status { pair: Option<String> },
    /// Check Git availability, stored state and project roots (no network/auth checks).
    Doctor,
    /// Inspect legacy state without modifying it.
    Migration {
        #[command(subcommand)]
        command: MigrationCommand,
    },
    #[command(external_subcommand)]
    Unsupported(Vec<OsString>),
}

#[derive(Debug, Args)]
#[command(group(ArgGroup::new("operation").required(true).args(["check", "from", "rollback", "online"])))]
pub struct UpdateArgs {
    /// Query the public release listing (requires network; does not install).
    #[arg(long)]
    pub check: bool,
    /// Use a local signed bundle (provenance verification may contact GitHub).
    #[arg(long, requires_all = ["to", "commit", "yes"])]
    pub from: Option<PathBuf>,
    /// Expected Cargo version, independently obtained from the run.
    #[arg(long, requires = "from")]
    pub to: Option<String>,
    /// Expected full official run commit, not read from the bundle.
    #[arg(long, requires = "from")]
    pub commit: Option<String>,
    /// Install into a new private root instead of upgrading the active installation.
    #[arg(long, requires = "from")]
    pub install_root: Option<PathBuf>,
    /// Switch back to the previous managed generation without network access.
    #[arg(long, requires = "yes")]
    pub rollback: bool,
    /// Check, verify and install a newer release from the official GitHub repository.
    #[arg(long, requires = "yes")]
    pub online: bool,
    /// Explicitly accept the main-branch rehearsal signing policy.
    #[arg(long, conflicts_with_all = ["check", "online"])]
    pub rehearsal: bool,
    /// Explicitly approve local installation, upgrade or rollback.
    #[arg(long, conflicts_with = "check")]
    pub yes: bool,
}

#[derive(Debug, Subcommand)]
pub enum ProjectCommand {
    /// Preview without writing, or initialize a new Git root and pair it with an existing Private root.
    #[command(group(ArgGroup::new("project-input").required(true).arg("name")))]
    Init(ProjectInitArgs),
}

#[derive(Debug, Args)]
pub struct ProjectInitArgs {
    /// Name of the new pair (requires both --private and --git).
    #[arg(requires_all = ["private", "git"])]
    pub name: Option<String>,
    /// Existing Private directory, outside any Git worktree.
    #[arg(long, requires = "name")]
    pub private: Option<PathBuf>,
    /// New, separate directory for the Git worktree.
    #[arg(long, requires = "name")]
    pub git: Option<PathBuf>,
    /// File selection profile for the pair (defaults to default).
    #[arg(long, requires = "name")]
    pub profile: Option<String>,
    /// Explicitly approve creating the Git root and saving the pair; omitted means preview.
    #[arg(long, requires = "name")]
    pub yes: bool,
}

#[derive(Debug, Subcommand)]
pub enum PairCommand {
    Add {
        name: String,
        #[arg(long)]
        private: PathBuf,
        #[arg(long)]
        git: PathBuf,
        #[arg(long, default_value = "default")]
        profile: String,
    },
    List,
    Show {
        pair: String,
    },
    Rename {
        pair: String,
        name: String,
    },
    /// Review or replace both roots with a fresh Pair identity (no files are moved).
    Rebind {
        pair: String,
        #[arg(long)]
        private: PathBuf,
        #[arg(long)]
        git: PathBuf,
        #[arg(long)]
        yes: bool,
    },
    /// Unlink metadata only. Never delete either project directory.
    Remove {
        pair: String,
    },
    SetProfile {
        pair: String,
        profile: String,
    },
}

#[derive(Debug, Default, Args)]
pub struct RuleArgs {
    /// Relative glob. Repeat for more rules; omission means no include restriction.
    #[arg(long = "include")]
    pub include: Vec<String>,
    #[arg(long = "exclude")]
    pub exclude: Vec<String>,
    #[arg(long = "preserve")]
    pub preserve: Vec<String>,
}

impl From<RuleArgs> for viberemote_core::model::Rules {
    fn from(args: RuleArgs) -> Self {
        Self {
            include: args.include,
            exclude: args.exclude,
            preserve: args.preserve,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum ProfileCommand {
    Add {
        name: String,
        #[command(flatten)]
        rules: RuleArgs,
    },
    List,
    Show {
        profile: String,
    },
    /// Preview adding one exclude rule and list every Pair using the current profile.
    PreviewExclude {
        #[arg(long)]
        pair: String,
        #[arg(long)]
        exclude: String,
        #[arg(long, value_enum)]
        scope: Option<ProfileExcludeScope>,
        #[arg(long, requires = "scope")]
        profile_name: Option<String>,
    },
    /// Apply an explicitly reviewed exclusion; refuse stale or different input.
    ApplyExclude {
        #[arg(long)]
        pair: String,
        #[arg(long)]
        exclude: String,
        #[arg(long, value_enum)]
        scope: ProfileExcludeScope,
        #[arg(long)]
        profile_name: Option<String>,
        #[arg(long)]
        expected_review: String,
        #[arg(long, required = true)]
        yes: bool,
    },
    /// Replace ALL custom rules; omitted lists become empty. Built-in safety remains.
    Set {
        profile: String,
        #[arg(long, required = true)]
        replace: bool,
        #[command(flatten)]
        rules: RuleArgs,
    },
    Remove {
        profile: String,
    },
    /// Classify relative paths without scanning or reading their contents.
    Check {
        profile: String,
        #[arg(required = true, num_args = 1..)]
        paths: Vec<String>,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ProfileExcludeScope {
    CurrentPair,
    SharedProfile,
}

impl ProfileExcludeScope {
    pub fn target(
        self,
        profile_name: Option<String>,
    ) -> viberemote_core::error::Result<viberemote_core::profile_edit::ExcludeTarget> {
        use viberemote_core::{error::Error, profile_edit::ExcludeTarget};
        match (self, profile_name) {
            (Self::CurrentPair, Some(profile_name)) => {
                Ok(ExcludeTarget::CurrentPair { profile_name })
            }
            (Self::SharedProfile, None) => Ok(ExcludeTarget::SharedProfile),
            _ => Err(Error::invalid(
                "Specify --profile-name only with --scope current-pair (required for that scope)",
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum SyncDirection {
    PrivateToGit,
    GitToPrivate,
    Bidirectional,
}
impl From<SyncDirection> for viberemote_core::sync::Direction {
    fn from(value: SyncDirection) -> Self {
        match value {
            SyncDirection::PrivateToGit => Self::PrivateToGit,
            SyncDirection::GitToPrivate => Self::GitToPrivate,
            SyncDirection::Bidirectional => Self::Bidirectional,
        }
    }
}

#[derive(Debug, Args)]
pub struct HistoryPage {
    #[arg(long, default_value_t = 0)]
    offset: usize,
    #[arg(long, default_value_t = 100)]
    limit: usize,
    /// Include retained operation, journal and backup file sizes.
    #[arg(long)]
    usage: bool,
}
impl HistoryPage {
    pub fn list(
        self,
        service: &viberemote_core::Service,
        kind: viberemote_core::history::Kind,
    ) -> viberemote_core::error::Result<serde_json::Value> {
        service.plan_history(kind, self.offset, self.limit, self.usage)
    }
}
#[derive(Debug, Args)]
pub struct PrunePlan {
    pub plan: String,
    /// Confirm removal; without this the command is a preview.
    #[arg(long)]
    pub yes: bool,
}

#[derive(Debug, Subcommand)]
pub enum SyncCommand {
    /// Save an immutable plan; never modify project files.
    Plan {
        pair: String,
        #[arg(long, value_enum, default_value = "bidirectional")]
        direction: SyncDirection,
        /// Return preview without saving an applicable plan.
        #[arg(long)]
        preview: bool,
    },
    Show {
        plan: String,
    },
    /// Page through saved plans (1..100 per page, newest file first).
    Plans(HistoryPage),
    /// Preview or remove one unused plan. Never removes recovery evidence.
    PrunePlan(PrunePlan),
    /// Revalidate and apply a previously reviewed plan; requires explicit confirmation.
    Apply {
        plan: String,
        #[arg(long, required = true)]
        yes: bool,
        /// Bind the apply to the exact plan returned by sync show.
        #[arg(long)]
        expected_review: Option<String>,
    },
    /// Inspect a durable operation journal and its recovery evidence.
    Inspect {
        operation: String,
    },
    /// Report the unfinished operation across all state directories sharing HOME.
    Pending,
    /// Roll back only recorded writes; refuses to overwrite subsequent external edits.
    Recover {
        operation: String,
        #[arg(long, required = true)]
        rollback: bool,
        #[arg(long, required = true)]
        yes: bool,
    },
    /// Preview or migrate legacy Btrfs directory identities without discarding the baseline.
    BaselineMigrate {
        pair: String,
        /// Apply the exact preview identified by this token.
        #[arg(long = "expected-review", requires = "yes")]
        review_token: Option<String>,
        /// Confirm migration of the original directory identities.
        #[arg(long, requires = "review_token")]
        yes: bool,
    },
    /// Discard common-baseline assumptions after policy/branch change; no project writes.
    BaselineReset {
        pair: String,
        #[arg(long, required = true)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum GitCommand {
    Status {
        pair: String,
    },
    /// Review only explicitly selected managed files; untracked contents are not included.
    Diff {
        pair: String,
        #[arg(long = "path", required = true)]
        paths: Vec<String>,
        #[arg(long)]
        cached: bool,
    },
    /// Local config audit only; never proof of remote authentication or write authorization.
    Identity {
        pair: String,
    },
    /// Manage verified GitHub account profiles (no credentials stored by VR).
    Account {
        #[command(subcommand)]
        command: GitAccountCommand,
    },
    /// List local author and remote account bindings for all Pairs.
    IdentityList {
        /// Fail unless every direction verifies, including failing on empty or unavailable projects.
        #[arg(long, requires = "online")]
        strict: bool,
        /// Verify bound GitHub accounts online; does not check repository permissions.
        #[arg(long)]
        online: bool,
    },
    /// Inspect author and account bindings; --online verifies identity, not repository permissions.
    IdentityCheck {
        pair: String,
        #[arg(long)]
        remote: Option<String>,
        #[arg(long)]
        online: bool,
    },
    /// Check GitHub API repository metadata for one existing bound direction. No Git transfer.
    RepositoryCheck {
        /// Exact VR Pair ID from the offline identity report.
        pair: String,
        #[arg(long)]
        remote: String,
        #[arg(long)]
        direction: EndpointDirection,
        #[arg(long)]
        account: String,
        /// Expected stable GitHub numeric account ID.
        #[arg(long)]
        subject: u64,
        /// Expected GitHub repository target as OWNER/REPO, without a URL or .git suffix.
        #[arg(long)]
        repository: String,
        /// Explicit consent to read the saved login and query GitHub.com.
        #[arg(long, required = true)]
        verify_online: bool,
    },
    /// Review a default author change locally. Omit both fields to review removal.
    AuthorPreview {
        pair: String,
        #[arg(long, requires = "email")]
        name: Option<String>,
        #[arg(long, requires = "name")]
        email: Option<String>,
    },
    /// Save the default commit author for this Pair without changing Git config.
    AuthorBind {
        pair: String,
        #[arg(long)]
        name: String,
        #[arg(long)]
        email: String,
        #[arg(long)]
        expected_review: Option<String>,
        #[arg(long, required = true)]
        yes: bool,
    },
    /// Remove the default author. Future commits require explicit author fields.
    AuthorUnbind {
        pair: String,
        #[arg(long)]
        expected_review: Option<String>,
        #[arg(long, required = true)]
        yes: bool,
    },
    /// Find managed Pairs with this bound author email (offline).
    AuthorFind {
        #[arg(long)]
        email: String,
    },
    /// Review or explicitly add an origin URL for an existing GitHub repository; no network access.
    AttachGithub {
        pair: String,
        /// GitHub owner (case-insensitive account name, not inferred from a folder).
        #[arg(long)]
        owner: String,
        #[arg(long)]
        repository: String,
        /// Required to change local Git configuration; omission is read-only preview.
        #[arg(long)]
        yes: bool,
    },
    /// Offline review for one Remote and one direction; omit --account to review removal.
    IdentityPreview {
        pair: String,
        #[arg(long)]
        remote: String,
        #[arg(long)]
        direction: EndpointDirection,
        #[arg(long)]
        account: Option<String>,
    },
    /// Bind a verified GitHub account, or use a legacy unverified identity reference for other transports.
    IdentityBind {
        pair: String,
        #[arg(long)]
        remote: String,
        #[arg(long, required_unless_present = "account")]
        identity_ref: Option<String>,
        #[arg(long, conflicts_with_all = ["identity_ref", "allow_external_auth", "ssh_public_key", "ssh_known_hosts"])]
        account: Option<String>,
        #[arg(long, requires = "account")]
        direction: Option<BindDirection>,
        #[arg(long)]
        allow_external_auth: bool,
        #[arg(long)]
        ssh_public_key: Option<PathBuf>,
        #[arg(long)]
        ssh_known_hosts: Option<PathBuf>,
        #[arg(long, requires_all = ["account", "direction", "verify_online"])]
        expected_review: Option<String>,
        /// Explicit permission to verify the reviewed sign-in with GitHub.com; no repository operation.
        #[arg(long, requires = "expected_review")]
        verify_online: bool,
        /// Require the reviewed account to use this approved native gh executable.
        #[arg(long, requires = "expected_review")]
        expected_gh_path: Option<PathBuf>,
        #[arg(long, required = true)]
        yes: bool,
    },
    /// Remove a managed GitHub account binding (default: both directions).
    IdentityUnbind {
        pair: String,
        #[arg(long)]
        remote: String,
        /// Revoke only the remote-wide legacy approval, not managed GitHub routes.
        #[arg(long, conflicts_with = "direction")]
        legacy: bool,
        #[arg(long)]
        direction: Option<BindDirection>,
        #[arg(long, requires = "direction", conflicts_with = "legacy")]
        expected_review: Option<String>,
        #[arg(long, required = true)]
        yes: bool,
    },
    /// Change an existing remote's GitHub HTTPS endpoint; no network access.
    RemoteSet {
        pair: String,
        #[arg(long)]
        remote: String,
        #[arg(long, default_value = "fetch")]
        direction: EndpointDirection,
        #[arg(
            long,
            required_unless_present = "inherit_fetch",
            conflicts_with = "inherit_fetch"
        )]
        url: Option<String>,
        #[arg(long)]
        inherit_fetch: bool,
        #[arg(long, required = true)]
        yes: bool,
    },
    /// Save a plan for an exact staging batch; does NOT stage yet.
    Stage {
        pair: String,
        #[arg(long = "path", required = true)]
        paths: Vec<String>,
        #[arg(long)]
        preview: bool,
    },
    /// Save a plan committing exactly all reviewed staged paths; does NOT commit yet.
    Commit {
        pair: String,
        #[arg(long = "path", required = true)]
        paths: Vec<String>,
        #[arg(long)]
        message: String,
        #[arg(long, requires = "author_email")]
        author_name: Option<String>,
        #[arg(long, requires = "author_name")]
        author_email: Option<String>,
        #[arg(long, required = true)]
        unsigned: bool,
        #[arg(long)]
        preview: bool,
    },
    /// Save a fetch plan. Preview/planning does not contact the remote.
    Fetch(GitRemoteArgs),
    /// Save a fast-forward integration plan from an already fetched ref; no implicit fetch.
    Pull(GitRemoteArgs),
    /// Save a non-force, single-branch push plan. Does not contact the remote yet.
    Push(GitRemoteArgs),
    Show {
        plan: String,
    },
    /// Page through saved plans (1..100 per page, newest file first).
    Plans(HistoryPage),
    /// Preview or remove one unused plan. Never removes recovery evidence.
    PrunePlan(PrunePlan),
    Apply {
        plan: String,
        #[arg(long, required = true)]
        yes: bool,
    },
    Pending,
    Inspect {
        operation: String,
    },
    /// Reconcile recorded results without reset/rollback/retry. Acknowledge uncertain network outcomes only after manual verification.
    Recover {
        operation: String,
        #[arg(long)]
        acknowledge_uncertain: bool,
        #[arg(long, required = true)]
        yes: bool,
    },
    #[command(external_subcommand)]
    Unsupported(Vec<OsString>),
}

#[derive(Debug, Args)]
pub struct GitRemoteArgs {
    pub pair: String,
    #[arg(long)]
    pub remote: String,
    #[arg(long)]
    pub branch: String,
    /// Non-secret label for legacy/local routes; normally omit for a managed GitHub binding.
    #[arg(long)]
    pub identity_ref: Option<String>,
    /// Approve external system Git helpers/SSH agent use (required for HTTPS/SSH execution).
    #[arg(long)]
    pub allow_external_auth: bool,
    #[arg(long)]
    pub preview: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum EndpointDirection {
    Fetch,
    Push,
}
impl From<EndpointDirection> for viberemote_core::git_write::RouteDirection {
    fn from(value: EndpointDirection) -> Self {
        match value {
            EndpointDirection::Fetch => Self::Fetch,
            EndpointDirection::Push => Self::Push,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum BindDirection {
    Both,
    Fetch,
    Push,
}
impl BindDirection {
    pub fn routes(self) -> &'static [viberemote_core::git_write::RouteDirection] {
        use viberemote_core::git_write::RouteDirection::*;
        match self {
            Self::Both => &[Fetch, Push],
            Self::Fetch => &[Fetch],
            Self::Push => &[Push],
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum AccountProvider {
    Github,
}

#[derive(Debug, Subcommand)]
pub enum GitAccountCommand {
    /// Verify and register an existing saved native gh login.
    Add {
        alias: String,
        #[arg(long, default_value = "github")]
        provider: AccountProvider,
        #[arg(long)]
        login: String,
        /// Path to native gh (default: /usr/bin/gh); do not pass a directory-routing wrapper.
        #[arg(long)]
        gh_path: Option<PathBuf>,
    },
    List,
    /// Show account metadata and its bound Pairs/remotes (offline).
    Show {
        alias: String,
    },
    /// Change the saved login spelling or native gh path; the verified GitHub ID must stay the same.
    Update {
        alias: String,
        #[arg(long)]
        login: Option<String>,
        #[arg(long)]
        gh_path: Option<PathBuf>,
        #[arg(long, required = true)]
        yes: bool,
    },
    /// Review registration or same-subject update without reading credentials.
    SavePreview {
        alias: String,
        #[arg(long)]
        mode: AccountSaveMode,
        #[arg(long)]
        login: String,
        #[arg(long)]
        gh_path: PathBuf,
    },
    /// Verify and save exactly the reviewed account registration or update.
    SaveReviewed {
        alias: String,
        #[arg(long)]
        mode: AccountSaveMode,
        #[arg(long)]
        login: String,
        #[arg(long)]
        gh_path: PathBuf,
        #[arg(long)]
        expected_review: String,
        #[arg(long, required = true)]
        verify_online: bool,
    },
    /// Review offline removal of an unused account record.
    RemovePreview {
        alias: String,
    },
    /// Remove an unused VR profile; does not log out of gh.
    Remove {
        alias: String,
        #[arg(long)]
        expected_review: Option<String>,
        #[arg(long, required = true)]
        yes: bool,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum AccountSaveMode {
    Add,
    Update,
}
impl From<AccountSaveMode> for viberemote_core::git_write::AccountSaveMode {
    fn from(mode: AccountSaveMode) -> Self {
        match mode {
            AccountSaveMode::Add => Self::Add,
            AccountSaveMode::Update => Self::Update,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum MigrationCommand {
    Inspect {
        /// Legacy VIBE_HOME root; never the new VR state directory.
        #[arg(long)]
        legacy_home: Option<PathBuf>,
    },
}
