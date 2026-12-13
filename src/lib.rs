mod capabilities;
mod cli;
mod managed;
mod protocol;
mod update;

use clap::Parser;
use cli::{
    BindDirection, Cli, Commands, GitAccountCommand, GitCommand, MigrationCommand, PairCommand,
    ProfileCommand, ProjectCommand, SyncCommand,
};
use serde_json::{json, Value};
use std::{env, ffi::OsString};
use viberemote_core::{
    error::{Error, ErrorCode, Result},
    git_write::Action,
    policy::Policy,
    sync::FILE_SYNC_SUPPORTED,
    Service,
};

pub fn main_entry() {
    let args = env::args_os().collect::<Vec<_>>();
    let json_mode = args.iter().any(|a| a == "--json");
    let request_id = raw_request_id(&args).unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    // Match vv/vc: a bare interactive invocation displays the same help as --help.
    // Keep --json without a command on the structured error path for automation.
    let parsed = if args.len() == 1 {
        Cli::try_parse_from([args[0].clone(), OsString::from("--help")])
    } else {
        Cli::try_parse_from(&args)
    };
    // A successfully parsed init with no project arguments is a help request.
    // Reuse Clap's explicit help path; global flags don't count as project input.
    let parsed = match parsed {
        Ok(cli) if matches!(&cli.command, Commands::Init(args) if args.name.is_none()) => {
            Cli::try_parse_from([
                args[0].clone(),
                OsString::from("init"),
                OsString::from("--help"),
            ])
        }
        other => other,
    };
    let result = match parsed {
        Ok(cli) if matches!(&cli.command, Commands::Update(args) if args.check) => {
            let result = update::check();
            let failed = result.is_err();
            return finish(protocol::emit_check(json_mode, &request_id, result), failed);
        }
        Ok(cli) => execute(cli),
        Err(error)
            if matches!(
                error.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            ) =>
        {
            if json_mode {
                Ok(json!({"help":error.to_string()}))
            } else {
                let _ = error.print();
                return;
            }
        }
        Err(_) if legacy_path_sync(&args) => Err(unsupported(&["sync".into(), "--private".into()])),
        Err(_) => Err(Error::invalid(
            "Invalid command-line arguments; run `vr --help` or `<command> --help` (Protocol 2.0)",
        )),
    };
    finish(
        protocol::emit(json_mode, &request_id, &result),
        result.is_err(),
    );
}

fn finish(output: std::io::Result<()>, failed: bool) {
    if let Err(error) = output {
        if error.kind() != std::io::ErrorKind::BrokenPipe {
            eprintln!("vr: failed to write output");
        }
        std::process::exit(1);
    }
    if failed {
        std::process::exit(1);
    }
}

fn raw_request_id(args: &[OsString]) -> Option<String> {
    for (i, arg) in args.iter().enumerate() {
        if arg == "--request-id" {
            return args.get(i + 1).and_then(|v| v.to_str()).map(str::to_owned);
        }
        if let Some(value) = arg.to_str().and_then(|s| s.strip_prefix("--request-id=")) {
            return Some(value.to_owned());
        }
    }
    None
}

fn execute(cli: Cli) -> Result<Value> {
    match &cli.command {
        Commands::Capabilities => return Ok(capabilities::capabilities()),
        Commands::Update(args) => return managed::execute(args),
        Commands::Unsupported(args) => return Err(unsupported(args)),
        Commands::Git {
            command: GitCommand::Unsupported(args),
        } => {
            let name = args.first().and_then(|s| s.to_str()).unwrap_or("");
            return Err(
                if ["stage", "commit", "fetch", "pull", "push"].contains(&name) {
                    unsupported(&["git".into()])
                } else {
                    Error::invalid("Unknown Git review command; run `vr git --help`")
                },
            );
        }
        Commands::Migration {
            command: MigrationCommand::Inspect { legacy_home },
        } => {
            return Ok(json!(viberemote_core::migration::inspect(
                legacy_home.as_deref()
            )?));
        }
        _ => {}
    }
    let service = Service::new(cli.state_dir.as_deref())?;
    match cli.command {
        Commands::Init(args)
        | Commands::Project {
            command: ProjectCommand::Init(args),
        } => {
            let (Some(name), Some(private), Some(git)) = (args.name, args.private, args.git) else {
                return Err(Error::invalid("Expected a pair name, --private and --git"));
            };
            service.init_project(
                &name,
                &private,
                &git,
                args.profile.as_deref().unwrap_or("default"),
                args.yes,
            )
        }
        Commands::Pair { command } => match command {
            PairCommand::Add {
                name,
                private,
                git,
                profile,
            } => Ok(json!({"pair":service.add_pair(&name, &private, &git, &profile)?})),
            PairCommand::List => Ok(json!({"pairs":service.store.load()?.pairs})),
            PairCommand::Show { pair } => Ok(json!({"pair":service.store.load()?.pair(&pair)?})),
            PairCommand::Rename { pair, name } => {
                Ok(json!({"pair":service.rename_pair(&pair, &name)?}))
            }
            PairCommand::Rebind {
                pair,
                private,
                git,
                yes,
            } => service.rebind_pair(&pair, &private, &git, yes),
            PairCommand::Remove { pair } => {
                Ok(json!({"removed":service.remove_pair(&pair)?,"projectFilesChanged":false}))
            }
            PairCommand::SetProfile { pair, profile } => {
                Ok(json!({"pair":service.set_pair_profile(&pair, &profile)?}))
            }
        },
        Commands::Profile { command } => match command {
            ProfileCommand::Add { name, rules } => {
                Ok(json!({"profile":service.add_profile(&name, rules.into())?}))
            }
            ProfileCommand::List => Ok(json!({"profiles":service.store.load()?.profiles})),
            ProfileCommand::Show { profile } => {
                Ok(json!({"profile":service.store.load()?.profile(&profile)?}))
            }
            ProfileCommand::PreviewExclude {
                pair,
                exclude,
                scope,
                profile_name,
            } => {
                let target = scope.map(|scope| scope.target(profile_name)).transpose()?;
                Ok(json!(service.preview_exclude(&pair, &exclude, target)?))
            }
            ProfileCommand::ApplyExclude {
                pair,
                exclude,
                scope,
                profile_name,
                expected_review,
                ..
            } => {
                let target = scope.target(profile_name)?;
                Ok(json!(service.apply_exclude(
                    &pair,
                    &exclude,
                    &target,
                    &expected_review
                )?))
            }
            ProfileCommand::Set { profile, rules, .. } => {
                Ok(json!({"profile":service.update_profile(&profile, rules.into())?}))
            }
            ProfileCommand::Remove { profile } => {
                Ok(json!({"removed":service.remove_profile(&profile)?}))
            }
            ProfileCommand::Check { profile, paths } => {
                let state = service.store.load()?;
                let profile = state.profile(&profile)?;
                let policy = Policy::new(&profile.rules)?;
                let items = paths
                    .iter()
                    .map(|path| Ok(json!({"path":path,"disposition":policy.classify(path)?})))
                    .collect::<Result<Vec<_>>>()?;
                Ok(
                    json!({"profileId":profile.id,"profileVersion":profile.version,"items":items,"contentsScanned":false}),
                )
            }
        },
        Commands::Sync { command } => match command {
            SyncCommand::Plan {
                pair,
                direction,
                preview,
            } => Ok(
                json!({"plan":service.sync_plan(&pair, direction.into(), !preview)?, "saved":!preview}),
            ),
            SyncCommand::Show { plan } => {
                let plan = service.sync_show(&plan)?;
                Ok(json!({"reviewToken":plan.review_token()?,"plan":plan}))
            }
            SyncCommand::Plans(args) => args.list(&service, viberemote_core::history::Kind::Sync),
            SyncCommand::PrunePlan(args) => {
                service.prune_plan(viberemote_core::history::Kind::Sync, &args.plan, args.yes)
            }
            SyncCommand::Apply {
                plan,
                expected_review,
                ..
            } => Ok(json!(
                service.sync_apply_reviewed(&plan, expected_review.as_deref())?
            )),
            SyncCommand::Pending => Ok(json!({"pending":service.sync_pending()?})),
            SyncCommand::Inspect { operation } => {
                Ok(json!({"journal":service.sync_inspect(&operation)?}))
            }
            SyncCommand::Recover { operation, .. } => Ok(json!(service.sync_recover(&operation)?)),
            SyncCommand::BaselineMigrate {
                pair, review_token, ..
            } => service.sync_migrate_baseline(&pair, review_token.as_deref()),
            SyncCommand::BaselineReset { pair, .. } => Ok(
                json!({"baseline":service.sync_reset_baseline(&pair)?,"projectFilesChanged":false}),
            ),
        },
        Commands::Git { command } => match command {
            GitCommand::Status { pair } => Ok(json!(service.git_status(&pair)?)),
            GitCommand::Diff {
                pair,
                paths,
                cached,
            } => Ok(json!(service.git_diff(&pair, &paths, cached)?)),
            GitCommand::Identity { pair } => Ok(
                json!({"identity": service.git_identity(&pair)?, "bindings":service.git_identity_bindings(&pair)?}),
            ),
            GitCommand::Account { command } => match command {
                GitAccountCommand::Add {
                    alias,
                    provider: cli::AccountProvider::Github,
                    login,
                    gh_path,
                } => Ok(
                    json!({"account":service.git_account_add(&alias, &login, gh_path.as_deref())?}),
                ),
                GitAccountCommand::List => service.git_accounts(),
                GitAccountCommand::Show { alias } => service.git_account_show(&alias),
                GitAccountCommand::Update {
                    alias,
                    login,
                    gh_path,
                    ..
                } => Ok(
                    json!({"account":service.git_account_update(&alias, login.as_deref(), gh_path.as_deref())?}),
                ),
                GitAccountCommand::SavePreview {
                    alias,
                    mode,
                    login,
                    gh_path,
                } => service.git_account_save_preview(&alias, mode.into(), &login, &gh_path),
                GitAccountCommand::SaveReviewed {
                    alias,
                    mode,
                    login,
                    gh_path,
                    expected_review,
                    verify_online,
                } => {
                    if !verify_online {
                        return Err(Error::invalid(
                            "Reviewed account changes require --verify-online",
                        ));
                    }
                    service.git_account_save_reviewed(
                        &alias,
                        mode.into(),
                        &login,
                        &gh_path,
                        &expected_review,
                    )
                }
                GitAccountCommand::RemovePreview { alias } => {
                    service.git_account_remove_preview(&alias)
                }
                GitAccountCommand::Remove {
                    alias,
                    expected_review,
                    ..
                } => Ok(
                    json!({"removed":service.git_account_remove_reviewed(&alias, expected_review.as_deref())?}),
                ),
            },
            GitCommand::IdentityList { online, strict } => {
                service.git_identity_list_checked(online, strict)
            }
            GitCommand::IdentityCheck {
                pair,
                remote,
                online,
            } => service.git_account_check(&pair, remote.as_deref(), online),
            GitCommand::RepositoryCheck {
                pair,
                remote,
                direction,
                account,
                subject,
                repository,
                verify_online,
            } => {
                if !verify_online {
                    return Err(Error::invalid(
                        "Repository diagnosis requires --verify-online",
                    ));
                }
                service.git_repository_check(
                    &pair,
                    &remote,
                    direction.into(),
                    &account,
                    subject,
                    &repository,
                )
            }
            GitCommand::AuthorPreview { pair, name, email } => {
                service.git_author_review(&pair, name.as_deref().zip(email.as_deref()))
            }
            GitCommand::AuthorBind {
                pair,
                name,
                email,
                expected_review,
                ..
            } => Ok(
                json!({"author":service.git_author_bind_reviewed(&pair, &name, &email, expected_review.as_deref())?}),
            ),
            GitCommand::AuthorUnbind {
                pair,
                expected_review,
                ..
            } => Ok(
                json!({"removed":service.git_author_unbind_reviewed(&pair,expected_review.as_deref())?}),
            ),
            GitCommand::AuthorFind { email } => service.git_author_find(&email),
            GitCommand::AttachGithub {
                pair,
                owner,
                repository,
                yes,
            } => service.attach_github(&pair, &owner, &repository, yes),
            GitCommand::IdentityPreview {
                pair,
                remote,
                direction,
                account,
            } => service.git_route_preview(&pair, &remote, direction.into(), account.as_deref()),
            GitCommand::IdentityBind {
                pair,
                remote,
                identity_ref,
                account,
                direction,
                allow_external_auth,
                ssh_public_key,
                ssh_known_hosts,
                expected_review,
                expected_gh_path,
                ..
            } => {
                if let Some(account) = account {
                    service.git_account_bind_guarded(
                        &pair,
                        &remote,
                        &account,
                        direction.unwrap_or(BindDirection::Both).routes(),
                        expected_review.as_deref(),
                        expected_gh_path.as_deref(),
                    )
                } else {
                    let reference = identity_ref
                        .as_deref()
                        .ok_or_else(|| Error::invalid("Specify --identity-ref or --account"))?;
                    Ok(
                        json!({"binding": service.git_identity_bind(&pair, &remote, reference, allow_external_auth, ssh_public_key, ssh_known_hosts)?}),
                    )
                }
            }
            GitCommand::IdentityUnbind {
                pair,
                remote,
                direction,
                legacy,
                expected_review,
                ..
            } => {
                if legacy {
                    service.git_legacy_unbind(&pair, &remote)
                } else {
                    service.git_account_unbind_reviewed(
                        &pair,
                        &remote,
                        direction.unwrap_or(BindDirection::Both).routes(),
                        expected_review.as_deref(),
                    )
                }
            }
            GitCommand::RemoteSet {
                pair,
                remote,
                direction,
                url,
                ..
            } => service.git_remote_set(&pair, &remote, direction.into(), url.as_deref()),
            GitCommand::Stage {
                pair,
                paths,
                preview,
            } => Ok(
                json!({"plan":service.git_plan(&pair, Action::Stage { paths }, preview)?, "saved":!preview}),
            ),
            GitCommand::Commit {
                pair,
                paths,
                message,
                author_name,
                author_email,
                preview,
                ..
            } => {
                if author_name.as_deref() == Some("") || author_email.as_deref() == Some("") {
                    return Err(Error::invalid("Explicit author fields cannot be empty"));
                }
                Ok(
                    json!({"plan":service.git_plan(&pair, Action::Commit { paths, message, author_name:author_name.unwrap_or_default(), author_email:author_email.unwrap_or_default() }, preview)?, "saved":!preview}),
                )
            }
            GitCommand::Fetch(args) => Ok(
                json!({"plan":service.git_plan(&args.pair, Action::Fetch { remote:args.remote, branch:args.branch, identity_ref:args.identity_ref.unwrap_or_default(), allow_external_auth:args.allow_external_auth }, args.preview)?, "saved":!args.preview}),
            ),
            GitCommand::Pull(args) => Ok(
                json!({"plan":service.git_plan(&args.pair, Action::Pull { remote:args.remote, branch:args.branch, identity_ref:args.identity_ref.unwrap_or_default(), allow_external_auth:args.allow_external_auth }, args.preview)?, "saved":!args.preview}),
            ),
            GitCommand::Push(args) => Ok(
                json!({"plan":service.git_plan(&args.pair, Action::Push { remote:args.remote, branch:args.branch, identity_ref:args.identity_ref.unwrap_or_default(), allow_external_auth:args.allow_external_auth }, args.preview)?, "saved":!args.preview}),
            ),
            GitCommand::Show { plan } => Ok(json!({"plan":service.git_show(&plan)?})),
            GitCommand::Plans(args) => args.list(&service, viberemote_core::history::Kind::Git),
            GitCommand::PrunePlan(args) => {
                service.prune_plan(viberemote_core::history::Kind::Git, &args.plan, args.yes)
            }
            GitCommand::Apply { plan, .. } => Ok(json!({"journal":service.git_apply(&plan)?})),
            GitCommand::Pending => Ok(json!({"pending":service.sync_pending()?})),
            GitCommand::Inspect { operation } => {
                Ok(json!({"journal":service.git_inspect(&operation)?}))
            }
            GitCommand::Recover {
                operation,
                acknowledge_uncertain,
                ..
            } => Ok(json!({"journal":service.git_recover(&operation, acknowledge_uncertain)?})),
            GitCommand::Unsupported(_) => unreachable!("handled before state resolution"),
        },
        Commands::Status { pair } => Ok(json!({
            "stateDirectory":service.store.root(),"pairs":service.health(pair.as_deref())?,
            "fileSyncAvailable":FILE_SYNC_SUPPORTED,"gitOperationsAvailable":cfg!(target_os = "linux"),
            "gitReviewAvailable":cfg!(target_os = "linux"),"gitWritesAvailable":cfg!(target_os = "linux"),"remoteChecked":false
        })),
        Commands::Doctor => Ok(service.doctor()),
        _ => unreachable!("handled before state resolution"),
    }
}

fn legacy_path_sync(args: &[OsString]) -> bool {
    let mut index = 1;
    while index < args.len() {
        let arg = args[index].to_string_lossy();
        if matches!(arg.as_ref(), "--state-dir" | "--request-id") {
            index += 2;
            continue;
        }
        if arg.starts_with('-') {
            index += 1;
            continue;
        }
        return arg == "sync"
            && args[index + 1..].iter().any(|a| {
                let a = a.to_string_lossy();
                ["--private", "--git", "--apply"]
                    .iter()
                    .any(|flag| a == *flag || a.starts_with(&format!("{flag}=")))
            });
    }
    false
}

fn unsupported(args: &[OsString]) -> Error {
    let command = args.first().and_then(|s| s.to_str()).unwrap_or("");
    if ["push", "pull", "remote", "log", "watch", "auth", "repair"].contains(&command)
        || (command == "sync"
            && args
                .iter()
                .any(|s| s == "--private" || s == "--git" || s == "--apply"))
    {
        Error::new(ErrorCode::LegacyCommandDisabled,
            "Legacy snapshot/path-sync commands are disabled in v0.2. No project, hook or remote was changed. Run `vr migration inspect`, then create an explicit pair. Do not reuse old `vr push` hooks.")
    } else if matches!(command, "sync" | "git") {
        Error::new(ErrorCode::FeatureUnavailable,
            "Git write operations are not enabled in this staged alpha; inspect `vr capabilities --json`.")
    } else {
        Error::invalid("Unknown command; run `vr --help`")
    }
}
