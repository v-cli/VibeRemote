# VibeRemote (vr)

VibeRemote pairs an existing private project directory with a separate Git working tree. It supports reviewed file synchronization and controlled Git collaboration without treating the Git repository as a full private backup.

**Status: `0.2.0-alpha.10`.** Linux supports local sync and controlled Git operations. Windows supports experimental local sync only. macOS is not supported for these writes. Deletion propagation and signed commits are not supported. GitHub.com HTTPS account routing is implemented on Linux; isolated tests do not establish real-account or production readiness.

## Install and test

Use Rust 1.90 or later and install system Git. Once this version is published:

```sh
cargo install viberemote --version 0.2.0-alpha.7 --locked
vr capabilities
vr doctor
```

From a standalone checkout, `cargo build --release --locked --bins` builds `vr` and `viberemote` using the in-repository core; it neither installs them nor needs a checkout of another project. Run `cargo test --workspace --locked` for the default tests. On Windows, run `cargo test --locked --target-dir target/test-hooks --test windows_sync --features test-hooks` for experimental local sync coverage. Keep distributable builds on default features.

## Check for a new VR release

```sh
vr update --check
viberemote update --check --json
```

This explicit check queries the public GitHub Releases list for `v-cli/VibeRemote` over HTTPS without using Git/`gh` credentials, a proxy, mirrors, or redirects. It needs no project, Git installation, or VR state. It does not download release assets, verify a release signature, install files, or save a cache. There is no background check; bare `vr update` is an argument error.

The channel comes from the installed Cargo version: stable excludes drafts and prereleases; preview can also discover prereleases. Versions are compared by SemVer precedence. In the Protocol 2.0 envelope, `data.status` is `updateAvailable`, `upToDate` (no newer eligible version), or `noEligibleRelease`. A failed check exits nonzero (`UPDATE_UNAVAILABLE` for network/service availability, `UPDATE_CHECK_FAILED` for unusable metadata). Discovery is not a promise that an asset exists for your platform. Use your original installation method to upgrade.

## Portable package rehearsal (not a public release)

The manually dispatched **VR portable rehearsal** workflow on official `main` builds Linux GNU x64 (`.tar.gz`, Ubuntu 22.04 runner) and Windows MSVC x64 (`.zip`, Windows Server 2022 runner; experimental local sync only). Both archives contain `vr`, `viberemote`, `LICENSE` and `README.md`. The workflow uploads `vr-portable-rehearsal` only after both signed-archive installation smoke tests pass. It neither creates a tag/Release nor provides automatic updates. Other platforms and older systems are not validated by this rehearsal.

With Python 3.9+ and a current GitHub CLI on a trusted `PATH`, download the combined artifact from a successful official run. From a trusted checkout of the tools (not from the download), use the run's full `headSha` and independently known Cargo version:

```sh
python scripts/release.py verify ./download --rehearsal --version <version> --commit <run-head-sha>
python scripts/release.py install-rehearsal ./download --version <version> --commit <run-head-sha> --into ./vr-pilot
```

Keep these values independent of the downloaded manifest. Verification may contact GitHub for trust material; no assets are fetched by the installer. It verifies the official Actions provenance and signed archive digest before extracting the native package into a **new** directory. It will not replace an existing installation, edit `PATH`, or migrate state. Invoke the installed entry by its path (`./vr-pilot/vr` or `.\vr-pilot\vr.exe`); uninstall by removing that directory only. Main-branch provenance is rejected by the default tag verification policy. Provenance is not OS code signing.

## Managed installation rehearsal: local upgrade and rollback

This is separate from the portable rehearsal. It uses an explicit new, private local install root (on Windows, choose a local fixed drive under a directory writable only by you). Do not use a project, shared directory, or an existing Cargo/portable/system installation. Use a trusted VR binary containing the managed installer, Python 3.9+ on a trusted absolute `PATH`, and GitHub CLI (`gh`) for provenance verification. Only the official **VR managed rehearsal** workflow on `main` can supply these bundles. Obtain each expected `.pilot.N` version and full run commit independently of the download. For example, with a successful run and downloaded bundles in `base` and `next`:

```sh
vr update --install-root ./vr-managed --from ./base --to <first-version> --commit <run-head-sha> --rehearsal --yes
./vr-managed/bin/vr update --from ./next --to <second-version> --commit <run-head-sha> --rehearsal --yes
./vr-managed/bin/viberemote update --rollback --rehearsal --yes
```

On Windows, use the corresponding `bin\vr.exe` and `bin\viberemote.exe`. Both entries select the same active generation. Upgrades and rollback validate the installation and switch a single version record; they never replace running executables. Exiting processes may still use the older files; the rehearsal retains old generations. Rollback needs Python but not `gh` or a network. `--from` reads a local bundle but `gh` may contact GitHub for trust material. All commands support the Protocol 2.0 `--json` envelope. These mutation paths are not advertised in `capabilities` for automation; the listed `update` capability still means `--check` only.

## Official managed releases (publication not yet enabled)

When official signed artifacts become available, use the same `--install-root` command above **without** `--rehearsal`, taking the expected version and full commit from the trusted official tag. This creates a separate official installation; it never takes over a rehearsal, portable, Cargo, or system installation. Use `vr update --online --yes` (optionally `--json`) from that installation for an explicitly authorized upgrade; use `vr update --rollback --yes` for an offline rollback. If no newer eligible release exists, online update succeeds without replacing anything. Stable excludes prereleases.

Online update anonymously checks only the official repository, resolves the selected tag to its commit, and verifies the signed `release.json` against that tag, commit, and the official `managed-release.yml` workflow. Only then does it fetch the native archive and check its signed size and SHA-256 before switching generations. Proofs from `main`, prereleases on the stable channel, and other installation methods do not acquire upgrade authority. No mirrors or background checks are supported; the archive download may redirect once to GitHub's official asset CDN.

For maintainers: protect `v*` tags, require `v<Cargo version>`, and review both per-target native smoke results before manually publishing the entire verified `vr-official-managed-candidate` artifact to that same tag. Never overwrite same-version assets; keep `release.json` and its attestation together. The tag workflow does not create or publish a Release. No formal tag-to-tag online upgrade has been validated yet.

## Pair two existing directories

```sh
vr pair add my-app --private ~/Private/my-app --git ~/Git/my-app
vr pair show my-app
```

The roots must be independent. The private root must not be inside a Git repository. Use `vr pair add` if you already have a regular, initialized Git worktree. On Linux, `vr init` by itself shows setup help without writing anything. To preview creating a new Git worktree and pair:

```sh
vr init my-app --private ~/Private/my-app --git ~/Git/my-app
```

The Git destination must not exist. Review the preview, then repeat the same command with `--yes` to initialize the worktree and save the pair. `vr project init` still works the same way. Neither command copies files, commits, or creates a GitHub repository. Use `vr sync plan my-app --direction private-to-git --preview` to review what would be synchronized next.

## Review and apply a sync

```sh
vr sync plan my-app --direction private-to-git --preview
vr sync plan my-app --direction private-to-git --json
vr sync show <plan-id>
vr sync apply <plan-id> --yes
```

`private-to-git`, `git-to-private`, and `bidirectional` select the direction. Review `operations`, `conflicts`, and `deferred` before applying. Any conflict or deletion candidate blocks the whole plan. Different same-named files without a common baseline are conflicts; VibeRemote does not select the newest file or force an overwrite. Changing inputs, Git state, roots, or policy can invalidate saved plans. Sync does not stage, commit, or push.

If `PLAN_STALE` occurs, generate and review a new plan; do not reset the baseline. On Linux/Btrfs, current baselines identify directories by filesystem UUID, subvolume ID, inode and creation time, so a device-number change after a reboot no longer invalidates them. A saved plan still has to match the current working state.

If `BASELINE_MIGRATION_REQUIRED` lists legacy Btrfs identities, preview the one-time migration:

```sh
vr sync baseline-migrate my-app --json
# Verify these are the original directories and subvolumes, not clones or snapshots.
vr sync baseline-migrate my-app --expected-review <review-token> --yes --json
vr sync plan my-app --direction private-to-git --preview
```

Use `data.reviewToken` from the preview. The migration keeps the common-file history and changes only VR baseline metadata. If the old device number changed and the baseline is nonempty, at least one managed file must still match the baseline on both sides as corroboration. Old records cannot prove the original filesystem or subvolume, so only confirm when you have verified the roots independently. A changed branch, profile, or strongly identified root is not migratable; review the specific `BASELINE_RESET_REQUIRED` mismatch before considering a reset or rebind. Older VR builds cannot use the new Btrfs baseline identity for new plans.

The built-in policy protects internal metadata, common credential paths, dependencies, and build output. Rules from both roots' `.gitignore` and `.v-cli-ignore` files further restrict the scan; the files themselves are not transferred. The path policy is not a complete secrets scanner. For project-specific policy:

```sh
vr profile add release --exclude '.docs-private' --exclude 'scratch'
vr pair set-profile my-app release
vr profile check --help
```

Custom rules are globs, not gitignore syntax. `profile check` classifies paths without applying the per-directory ignore files; the plan shows the actual managed scope. Windows rejects managed links, reparse points, and read-only files. Filesystem permissions and metadata are not fully replicated. Review backups and recovery records before changing or resetting a baseline.

## Git collaboration on Linux

Use `vr git status`, `vr git diff`, and `vr git identity-check` to inspect a pair. Author metadata, remote authentication, and repository authorization are distinct. Register the intended GitHub CLI login with `vr git account add`, bind each remote direction with `vr git identity-bind`, and configure the author separately with `vr git author-bind`. Run each subcommand with `--help` for the required arguments.

`vr git stage`, `commit`, `fetch`, `pull`, and `push` save plans. Inspect a plan with `vr git show <plan-id>` before `vr git apply <plan-id> --yes`. Pull is fast-forward only and does not fetch implicitly; push is non-force and single-branch. A configured origin does not prove that a GitHub repository exists or is private. Verify the intended destination and visibility independently before publishing.

## Recover from interruptions

Use `vr sync pending` and `vr sync inspect <operation-id>` before `vr sync recover <operation-id> --rollback --yes`. Recovery rolls back recorded writes only and refuses to replace subsequent edits. Do not delete pending records or journals. Use `vr git pending`, `vr git inspect`, and `vr git recover` for interrupted Git operations. Do not retry or acknowledge uncertain network writes until the remote result has been verified independently.

For automation use `--json` for a single Protocol 2.0 envelope and inspect its `ok`, `data`, and `error` fields. Use `vr migration inspect` to inventory old configuration; legacy shadow-repository and snapshot publication workflows are not supported by Protocol 2.0.

## License

Apache-2.0. See [LICENSE](LICENSE).
