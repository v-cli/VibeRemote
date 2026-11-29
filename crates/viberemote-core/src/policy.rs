//! Policy shared by the CLI and future planner. It does not read file contents.
use crate::{
    error::{Error, Result},
    model::Rules,
};
use globset::{GlobBuilder, GlobMatcher};
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    Managed,
    Internal,
    Sensitive,
    Preserved,
    Excluded,
    NotIncluded,
}

pub struct Policy {
    include: Vec<Rule>,
    exclude: Vec<Rule>,
    preserve: Vec<Rule>,
}

struct Rule {
    matcher: GlobMatcher,
    component: bool,
}

impl Rule {
    fn new(value: &str) -> Result<Self> {
        let normalized = value.strip_suffix('/').unwrap_or(value);
        if normalized.is_empty()
            || normalized.len() > 1024
            || normalized.starts_with(['/', '!', '~'])
            || normalized.contains(['\\', ':', '\0'])
            || normalized.split('/').any(|c| matches!(c, ".." | "." | ""))
            || normalized.chars().any(char::is_control)
        {
            return Err(Error::invalid("Invalid relative glob rule (no absolute paths, traversal, negation or backslashes)"));
        }
        let matcher = GlobBuilder::new(normalized)
            .literal_separator(true)
            .build()
            .map_err(|_| Error::invalid("Invalid glob syntax"))?
            .compile_matcher();
        Ok(Self {
            matcher,
            component: !normalized.contains('/'),
        })
    }

    fn matches(&self, path: &str) -> bool {
        if self.component {
            path.split('/').any(|part| self.matcher.is_match(part))
        } else {
            self.matcher.is_match(path)
                || path
                    .match_indices('/')
                    .any(|(end, _)| self.matcher.is_match(&path[..end]))
        }
    }
}

impl Policy {
    pub fn new(rules: &Rules) -> Result<Self> {
        if rules.include.len() + rules.exclude.len() + rules.preserve.len() > 1024 {
            return Err(Error::invalid("At most 1024 profile rules are supported"));
        }
        let compile = |values: &[String]| {
            values
                .iter()
                .map(|v| Rule::new(v))
                .collect::<Result<Vec<_>>>()
        };
        Ok(Self {
            include: compile(&rules.include)?,
            exclude: compile(&rules.exclude)?,
            preserve: compile(&rules.preserve)?,
        })
    }

    pub fn classify(&self, relative: &str) -> Result<Disposition> {
        validate_relative(relative)?;
        let parts = relative
            .split('/')
            .map(str::to_ascii_lowercase)
            .collect::<Vec<_>>();
        if parts.iter().any(|p| is_internal_component(p)) {
            return Ok(Disposition::Internal);
        }
        if parts.iter().any(|p| is_sensitive_component(p)) {
            return Ok(Disposition::Sensitive);
        }
        if parts.iter().any(|p| is_local_component(p))
            || self.preserve.iter().any(|r| r.matches(relative))
        {
            return Ok(Disposition::Preserved);
        }
        if self.exclude.iter().any(|r| r.matches(relative)) {
            return Ok(Disposition::Excluded);
        }
        if !self.include.is_empty() && !self.include.iter().any(|r| r.matches(relative)) {
            return Ok(Disposition::NotIncluded);
        }
        Ok(Disposition::Managed)
    }
}

pub fn validate_relative(path: &str) -> Result<()> {
    if path.is_empty()
        || path.contains(['\\', ':', '\0'])
        || path.split('/').any(|p| matches!(p, "" | "." | ".."))
        || path.chars().any(char::is_control)
    {
        return Err(Error::invalid("Expected a portable relative file path"));
    }
    Ok(())
}

pub fn is_internal_component(name: &str) -> bool {
    matches!(name, ".git" | ".v-cli")
        || name.starts_with(".vibegui-")
        || name.starts_with(".viberemote-")
}

pub fn is_local_component(name: &str) -> bool {
    matches!(
        name,
        "node_modules" | "target" | "dist" | "build" | ".cache" | "__pycache__" | ".venv" | "venv"
    )
}

fn is_sensitive_component(name: &str) -> bool {
    name == ".env"
        || name.starts_with(".env.")
        || matches!(
            name,
            ".ssh"
                | ".aws"
                | ".gnupg"
                | ".npmrc"
                | ".netrc"
                | ".pypirc"
                | "id_rsa"
                | "id_ed25519"
                | "id_dsa"
                | "id_ecdsa"
        )
        || name.ends_with(".pem")
        || name.ends_with(".key")
        || name.ends_with(".p12")
        || name.ends_with(".pfx")
        || name.contains("credential")
        || name.contains("secret")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_local_and_sensitive_files_are_not_managed() {
        let policy = Policy::new(&Rules::default()).unwrap();
        for p in [
            "node_modules/a",
            "packages/a/node_modules/b",
            "src/target/x",
        ] {
            assert_eq!(policy.classify(p).unwrap(), Disposition::Preserved);
        }
        for p in [
            ".env",
            "app/.env.production",
            ".ssh/config",
            "keys/private.pem",
            ".env.example",
        ] {
            assert_eq!(policy.classify(p).unwrap(), Disposition::Sensitive);
        }
        assert_eq!(
            policy.classify("src/main.rs").unwrap(),
            Disposition::Managed
        );
        assert_eq!(
            policy.classify("src/.git/config").unwrap(),
            Disposition::Internal
        );
    }

    #[test]
    fn rules_cannot_override_protection_and_globs_have_declared_semantics() {
        let policy = Policy::new(&Rules {
            include: vec!["src/**".into(), ".env".into()],
            exclude: vec!["*.tmp".into()],
            preserve: vec!["src/local".into()],
        })
        .unwrap();
        assert_eq!(policy.classify(".env").unwrap(), Disposition::Sensitive);
        assert_eq!(
            policy.classify("src/local/a").unwrap(),
            Disposition::Preserved
        );
        assert_eq!(
            policy.classify("src/deep/a.tmp").unwrap(),
            Disposition::Excluded
        );
        assert_eq!(
            policy.classify("src/deep/a.rs").unwrap(),
            Disposition::Managed
        );
        assert_eq!(policy.classify("docs/a").unwrap(), Disposition::NotIncluded);
    }

    #[test]
    fn reject_invalid_rules_and_paths() {
        for s in ["../x", "/x", "a/../b", "!a", "C:/key", "a\\b", "[", "a//b"] {
            assert!(Rule::new(s).is_err(), "{s}");
        }
        for s in ["../x", "/x", "a/../b", "C:/key", "a\\b", "a//b"] {
            assert!(validate_relative(s).is_err(), "{s}");
        }
    }
}
