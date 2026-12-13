use crate::protocol;
use serde_json::{json, Value};
use viberemote_core::sync::FILE_SYNC_SUPPORTED;

pub fn capabilities() -> Value {
    let string = || json!({"type":"string"});
    let array = || json!({"type":"array","items":{"type":"string"}});
    let page = || json!({"offset":{"type":"integer","minimum":0},"limit":{"type":"integer","minimum":1,"maximum":100},"usage":{"type":"boolean"}});
    let prune = || json!({"plan":string(),"yes":{"type":"boolean"}});
    let command = |name: &str, read_only: bool, properties: Value, required: &[&str]| {
        json!({
            "name":name,"readOnly":read_only,"supportsDryRun":false,
            "supportsStream":false,"supportsCancel":false,
            "requiresProject":false,"requiresNetwork":false,"requiresIdentity":false,
            "riskLevel":if read_only {"low"} else {"medium"},
            "argumentsSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false}
        })
    };
    let mut update = command("update", true, json!({"check":{"const":true}}), &["check"]);
    update["requiresNetwork"] = json!(true);
    let mut result = json!({
        "protocolVersion":protocol::VERSION,"tool":"vr","toolVersion":protocol::TOOL_VERSION,
        "stateSchemaVersion":1,
        "implementationStage":"git-collaboration-alpha",
        "commands":[
            command("capabilities",true,json!({}),&[]),
            update,
            command("pair.add",false,json!({"name":string(),"private":string(),"git":string(),"profile":string()}),&["name","private","git"]),
            command("pair.list",true,json!({}),&[]),
            command("pair.show",true,json!({"pair":string()}),&["pair"]),
            command("pair.rename",false,json!({"pair":string(),"name":string()}),&["pair","name"]),
            command("pair.remove",false,json!({"pair":string()}),&["pair"]),
            command("pair.set-profile",false,json!({"pair":string(),"profile":string()}),&["pair","profile"]),
            command("profile.add",false,json!({"name":string(),"include":array(),"exclude":array(),"preserve":array()}),&["name"]),
            command("profile.list",true,json!({}),&[]),
            command("profile.show",true,json!({"profile":string()}),&["profile"]),
            command("profile.preview-exclude",true,json!({"pair":string(),"exclude":string(),"scope":{"enum":["current-pair","shared-profile"]},"profileName":string()}),&["pair","exclude"]),
            command("profile.apply-exclude",false,json!({"pair":string(),"exclude":string(),"scope":{"enum":["current-pair","shared-profile"]},"profileName":string(),"expectedReview":string(),"yes":{"const":true}}),&["pair","exclude","scope","expectedReview","yes"]),
            command("profile.set",false,json!({"profile":string(),"replace":{"const":true},"include":array(),"exclude":array(),"preserve":array()}),&["profile","replace"]),
            command("profile.remove",false,json!({"profile":string()}),&["profile"]),
            command("profile.check",true,json!({"profile":string(),"paths":{"type":"array","minItems":1,"items":{"type":"string"}}}),&["profile","paths"]),
            command("status",true,json!({"pair":string()}),&[]),
            command("doctor",true,json!({}),&[]),
            command("migration.inspect",true,json!({"legacyHome":string()}),&[])
        ],
        "dependencies":["git"],
        "authenticationProviders":if cfg!(target_os = "linux") {
            json!([{"provider":"github","host":"github.com","transport":"https","requires":["native gh login","/usr/bin/git","/usr/bin/curl"],"verification":"credential-and-stable-account-id","realRemoteAcceptance":false}])
        } else { json!([]) },
        "safetyDefaults":{
            "privateRemainsNonGit":true,"deletePolicy":"never","symlinkPolicy":"reject",
            "sensitiveOverrides":false,"lineEndingPolicy":"preserve",
            "permissionPolicy":if cfg!(windows) { "inherit-target-directory-acl; reject-readonly" } else { "preserve" },
            "powerLossRecoveryValidated":false,
            "snapshotPublishing":false,"fileSyncEnabled":FILE_SYNC_SUPPORTED,"gitWritesEnabled":cfg!(target_os = "linux"),"remoteAuthenticationVerified":false,"networkAcceptance":"local-bare-only"
        },
        "compatibility":{"legacyProtocol":"1.0","legacyWritesDisabled":true,"guiMigrationRequired":true}
    });
    if cfg!(target_os = "linux") {
        let commands = result["commands"].as_array_mut().expect("commands array");
        for name in ["init", "project.init"] {
            commands.push(command(name, false, json!({"name":string(),"private":string(),"git":string(),"profile":string(),"yes":{"type":"boolean"}}), &["name","private","git"]));
        }
        commands.extend([
            command("git.status",true,json!({"pair":string()}),&["pair"]),
            command("git.identity",true,json!({"pair":string()}),&["pair"]),
            command("git.identity-check",true,json!({"pair":string(),"remote":string(),"online":{"type":"boolean"}}),&["pair"]),
            command("git.identity-preview",true,json!({"pair":string(),"remote":string(),"direction":{"enum":["fetch","push"]},"account":string()}),&["pair","remote","direction"]),
            command("git.identity-list",true,json!({"online":{"type":"boolean"},"strict":{"const":true}}),&[]),
            command("git.repository-check",true,json!({"pair":string(),"remote":string(),"direction":{"enum":["fetch","push"]},"account":string(),"subject":{"type":"integer","minimum":1},"repository":string(),"verifyOnline":{"const":true}}),&["pair","remote","direction","account","subject","repository","verifyOnline"]),
            command("git.account.add",false,json!({"alias":string(),"provider":{"enum":["github"]},"login":string(),"ghPath":string()}),&["alias","login"]),
            command("git.account.list",true,json!({}),&[]),
            command("git.account.show",true,json!({"alias":string()}),&["alias"]),
            command("git.account.update",false,json!({"alias":string(),"login":string(),"ghPath":string(),"yes":{"const":true}}),&["alias","yes"]),
            command("git.account.save-preview",true,json!({"alias":string(),"mode":{"enum":["add","update"]},"login":string(),"ghPath":string()}),&["alias","mode","login","ghPath"]),
            command("git.account.save-reviewed",false,json!({"alias":string(),"mode":{"enum":["add","update"]},"login":string(),"ghPath":string(),"expectedReview":string(),"verifyOnline":{"const":true}}),&["alias","mode","login","ghPath","expectedReview","verifyOnline"]),
            command("git.account.remove-preview",true,json!({"alias":string()}),&["alias"]),
            command("git.account.remove",false,json!({"alias":string(),"expectedReview":string(),"yes":{"const":true}}),&["alias","yes"]),
            command("git.author-preview",true,json!({"pair":string(),"name":string(),"email":string()}),&["pair"]),
            command("git.author-bind",false,json!({"pair":string(),"name":string(),"email":string(),"expectedReview":string(),"yes":{"const":true}}),&["pair","name","email","yes"]),
            command("git.author-unbind",false,json!({"pair":string(),"expectedReview":string(),"yes":{"const":true}}),&["pair","yes"]),
            command("git.author-find",true,json!({"email":string()}),&["email"]),
            command("git.attach-github",false,json!({"pair":string(),"owner":string(),"repository":string(),"yes":{"type":"boolean"}}),&["pair","owner","repository"]),
            command("git.diff",true,json!({"pair":string(),"paths":{"type":"array","minItems":1,"maxItems":256,"items":{"type":"string"}},"cached":{"type":"boolean"}}),&["pair","paths"]),
            command("git.identity-bind",false,json!({"pair":string(),"remote":string(),"account":string(),"direction":{"enum":["both","fetch","push"]},"identityRef":string(),"allowExternalAuth":{"type":"boolean"},"sshPublicKey":string(),"sshKnownHosts":string(),"expectedReview":string(),"verifyOnline":{"const":true},"expectedGhPath":string(),"yes":{"const":true}}),&["pair","remote","yes"]),
            command("git.identity-unbind",false,json!({"pair":string(),"remote":string(),"legacy":{"const":true},"direction":{"enum":["both","fetch","push"]},"expectedReview":string(),"yes":{"const":true}}),&["pair","remote","yes"]),
            command("git.remote-set",false,json!({"pair":string(),"remote":string(),"direction":{"enum":["fetch","push"]},"url":string(),"inheritFetch":{"const":true},"yes":{"const":true}}),&["pair","remote","yes"]),
            command("git.stage",false,json!({"pair":string(),"paths":array(),"preview":{"type":"boolean"}}),&["pair","paths"]),
            command("git.commit",false,json!({"pair":string(),"paths":array(),"message":string(),"authorName":string(),"authorEmail":string(),"unsigned":{"const":true},"preview":{"type":"boolean"}}),&["pair","paths","message","unsigned"]),
            command("git.fetch",false,json!({"pair":string(),"remote":string(),"branch":string(),"identityRef":string(),"allowExternalAuth":{"type":"boolean"},"preview":{"type":"boolean"}}),&["pair","remote","branch"]),
            command("git.pull",false,json!({"pair":string(),"remote":string(),"branch":string(),"identityRef":string(),"allowExternalAuth":{"type":"boolean"},"preview":{"type":"boolean"}}),&["pair","remote","branch"]),
            command("git.push",false,json!({"pair":string(),"remote":string(),"branch":string(),"identityRef":string(),"allowExternalAuth":{"type":"boolean"},"preview":{"type":"boolean"}}),&["pair","remote","branch"]),
            command("git.show",true,json!({"plan":string()}),&["plan"]),
            command("git.plans",true,page(),&[]),
            command("git.prune-plan",false,prune(),&["plan"]),
            command("git.apply",false,json!({"plan":string(),"yes":{"const":true}}),&["plan","yes"]),
            command("git.pending",true,json!({}),&[]),
            command("git.inspect",true,json!({"operation":string()}),&["operation"]),
            command("git.recover",false,json!({"operation":string(),"acknowledgeUncertain":{"type":"boolean"},"yes":{"const":true}}),&["operation","yes"]),
        ]);
    }
    if FILE_SYNC_SUPPORTED {
        let commands = result["commands"].as_array_mut().expect("commands array");
        commands.extend([
            command("pair.rebind",false,json!({"pair":string(),"private":string(),"git":string(),"yes":{"type":"boolean"}}),&["pair","private","git"]),
            command("sync.plan",false,json!({"pair":string(),"direction":{"enum":["private-to-git","git-to-private","bidirectional"]},"preview":{"type":"boolean"}}),&["pair"]),
            command("sync.show",true,json!({"plan":string()}),&["plan"]),
            command("sync.plans",true,page(),&[]),
            command("sync.prune-plan",false,prune(),&["plan"]),
            command("sync.pending",true,json!({}),&[]),
            command("sync.inspect",true,json!({"operation":string()}),&["operation"]),
            command("sync.apply",false,json!({"plan":string(),"yes":{"const":true},"expectedReview":{"type":"string","pattern":"^[0-9a-f]{64}$"}}),&["plan","yes"]),
            command("sync.recover",false,json!({"operation":string(),"rollback":{"const":true},"yes":{"const":true}}),&["operation","rollback","yes"]),
            command("sync.baseline-migrate",false,json!({"pair":string(),"expectedReview":string(),"yes":{"const":true}}),&["pair"]),
            command("sync.baseline-reset",false,json!({"pair":string(),"yes":{"const":true}}),&["pair","yes"]),
        ]);
        for entry in commands.iter_mut() {
            if entry["name"].as_str().is_some_and(|name| {
                name.starts_with("git.")
                    && !name.starts_with("git.account.")
                    && !matches!(
                        name,
                        "git.plans"
                            | "git.prune-plan"
                            | "git.identity-list"
                            | "git.author-find"
                            | "git.pending"
                            | "git.inspect"
                            | "git.show"
                            | "git.apply"
                            | "git.recover"
                    )
            }) {
                entry["requiresProject"] = json!(true);
            }
            if matches!(
                entry["name"].as_str(),
                Some("pair.rebind" | "sync.baseline-migrate")
            ) {
                entry["supportsDryRun"] = json!(true);
                entry["requiresProject"] = json!(true);
            }
            if entry["name"] == "git.diff" {
                entry["worktreeReviewHash"] = json!(true);
            }
            if entry["name"] == "sync.plan" {
                entry["requiresProject"] = json!(true);
            }
            if matches!(
                entry["name"].as_str(),
                Some("git.attach-github" | "sync.prune-plan" | "git.prune-plan")
            ) {
                entry["supportsDryRun"] = json!(true);
            }
            if matches!(entry["name"].as_str(), Some("init" | "project.init")) {
                entry["riskLevel"] = json!("high");
                entry["supportsDryRun"] = json!(true);
                entry["requiresProject"] = json!(true);
            }
            if entry["name"] == "git.apply" || entry["name"] == "git.recover" {
                entry["riskLevel"] = json!("high");
            }
            if ["git.fetch", "git.pull", "git.push"]
                .iter()
                .any(|n| entry["name"] == *n)
            {
                entry["requiresIdentity"] = json!(true);
            }
            match entry["name"].as_str().unwrap_or_default() {
                "git.apply" | "git.identity-check" | "git.identity-list" | "git.identity-bind" => {
                    entry["mayRequireNetwork"] = json!(true)
                }
                "git.account.add"
                | "git.account.update"
                | "git.account.save-reviewed"
                | "git.repository-check" => entry["requiresNetwork"] = json!(true),
                _ => {}
            }
            let schema = match entry["name"].as_str().unwrap_or_default() {
                "git.author-preview" => Some((
                    "dependentRequired",
                    json!({"name":["email"],"email":["name"]}),
                )),
                "git.identity-list" => Some((
                    "dependentSchemas",
                    json!({"strict":{"required":["online"],"properties":{"online":{"const":true}}}}),
                )),
                "git.identity-unbind" => Some(("not", json!({"required":["legacy","direction"]}))),
                "sync.baseline-migrate" => Some((
                    "dependentRequired",
                    json!({"expectedReview":["yes"],"yes":["expectedReview"]}),
                )),
                "git.identity-bind" => Some((
                    "oneOf",
                    json!([
                        {"required":["account"],"not":{"anyOf":[{"required":["identityRef"]},{"required":["allowExternalAuth"]},{"required":["sshPublicKey"]},{"required":["sshKnownHosts"]}]}},
                        {"required":["identityRef"],"not":{"required":["direction"]}}
                    ]),
                )),
                "git.commit" => Some((
                    "dependentRequired",
                    json!({"authorName":["authorEmail"],"authorEmail":["authorName"]}),
                )),
                "git.remote-set" => Some((
                    "oneOf",
                    json!([{"required":["url"]},{"required":["inheritFetch","direction"],"properties":{"direction":{"const":"push"}}}]),
                )),
                "git.account.update" => Some((
                    "anyOf",
                    json!([{"required":["login"]},{"required":["ghPath"]}]),
                )),
                _ => None,
            };
            if let Some((key, condition)) = schema {
                entry["argumentsSchema"][key] = condition;
            }
            match entry["name"].as_str().unwrap_or_default() {
                "git.identity-bind" => {
                    entry["argumentsSchema"]["dependentSchemas"] = json!({"expectedReview":{"required":["account","direction","verifyOnline"],"properties":{"direction":{"enum":["fetch","push"]}}},"verifyOnline":{"required":["expectedReview"]},"expectedGhPath":{"required":["expectedReview"]}})
                }
                "git.identity-unbind" => {
                    entry["argumentsSchema"]["dependentSchemas"] = json!({"expectedReview":{"required":["direction"],"properties":{"direction":{"enum":["fetch","push"]}}}})
                }
                _ => {}
            }
            if entry["name"] == "sync.apply" || entry["name"] == "sync.recover" {
                entry["riskLevel"] = json!("high");
            }
        }
    }
    result
}
