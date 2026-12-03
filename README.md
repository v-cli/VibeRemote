# VibeRemote (vr)

VibeRemote pairs an existing private project directory with a separate Git working tree. It supports reviewed file synchronization and controlled Git collaboration without treating the Git repository as a full private backup.

**Status: `0.2.0-alpha.6`.** Linux supports local sync and controlled Git operations. Windows supports experimental local sync only. macOS is not supported for these writes. Deletion propagation and signed commits are not supported. GitHub.com HTTPS account routing is implemented on Linux; isolated tests do not establish real-account or production readiness.

## Install and test

Use Rust 1.90 or later and install system Git. Once this version is published:

```sh
cargo install viberemote --version 0.2.0-alpha.6 --locked
vr capabilities
vr doctor
```

From a standalone checkout, `cargo build --release --locked --bins` builds `vr` and `viberemote` using the in-repository core; it neither installs them nor needs a checkout of another project. Run `cargo test --workspace --locked` for the default tests. On Windows, run `cargo test --locked --target-dir target/test-hooks --test windows_sync --features test-hooks` for experimental local sync coverage. Keep distributable builds on default features.

## Check for a new VR release

```sh
vr update --check
viberemote update --check --json
```

This explicit command queries the public GitHub Releases list for `v-cli/VibeRemote` over HTTPS without using Git/`gh` credentials, a proxy, mirrors, or redirects. It needs no project, Git installation, or VR state. It does not download release assets, verify a release signature, install files, or save a cache. There is no background check; bare `vr update` is an argument error.

The channel comes from the installed Cargo version: stable excludes drafts and prereleases; preview can also discover prereleases. Versions are compared by SemVer precedence. In the Protocol 2.0 envelope, `data.status` is `updateAvailable`, `upToDate` (no newer eligible version), or `noEligibleRelease`. A failed check exits nonzero (`UPDATE_UNAVAILABLE` for network/service availability, `UPDATE_CHECK_FAILED` for unusable metadata). Discovery is not a promise that an asset exists for your platform. Use your original installation method to upgrade.

## Pair two existing directories

```sh
vr pair add my-app --private ~/Private/my-app --git ~/Git/my-app
vr pair show my-app
```

The roots must be independent. The private root must not be inside a Git repository; the Git root must be the root of a regular, initialized working tree. Pairing does not copy files. On Linux, `vr project init my-app --private ~/Private/my-app --git ~/Git/my-app` previews creating a new Git working tree and pair. Pass `--yes` only after reviewing the preview. It does not create a GitHub repository.

## Review and apply a sync

```sh
vr sync plan my-app --direction private-to-git --preview
vr sync plan my-app --direction private-to-git --json
vr sync show <plan-id>
vr sync apply <plan-id> --yes
```

`private-to-git`, `git-to-private`, and `bidirectional` select the direction. Review `operations`, `conflicts`, and `deferred` before applying. Any conflict or deletion candidate blocks the whole plan. Different same-named files without a common baseline are conflicts; VibeRemote does not select the newest file or force an overwrite. Changing inputs, Git state, roots, or policy can invalidate saved plans. Sync does not stage, commit, or push.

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
