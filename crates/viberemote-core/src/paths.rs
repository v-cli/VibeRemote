//! Component-aware boundaries adapted from VibeHub's workspace path policy.
use crate::{
    error::{Error, ErrorCode, Result},
    policy::{is_internal_component, is_local_component},
    process::git_probe,
};
use std::{
    env, fs,
    path::{Component, Path, PathBuf},
};
use walkdir::WalkDir;

pub fn is_link_like(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        metadata.file_type().is_symlink()
            || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

pub fn overlaps(a: &Path, b: &Path) -> bool {
    fn components(path: &Path) -> Vec<String> {
        path.components()
            .map(|c| {
                let value = c.as_os_str().to_string_lossy();
                if cfg!(windows) {
                    value.to_lowercase()
                } else {
                    value.into_owned()
                }
            })
            .collect()
    }
    let a = components(a);
    let b = components(b);
    a.starts_with(&b) || b.starts_with(&a)
}

/// Lexically normalize without following links. Missing final components are allowed
/// only for the state directory; callers still inspect every existing component.
pub fn absolute(path: &Path) -> Result<PathBuf> {
    let expanded = match path.to_str() {
        Some("~") => {
            dirs::home_dir().ok_or_else(|| Error::invalid("Home directory unavailable"))?
        }
        Some(value) if value.starts_with("~/") => dirs::home_dir()
            .ok_or_else(|| Error::invalid("Home directory unavailable"))?
            .join(&value[2..]),
        _ => path.to_path_buf(),
    };
    if expanded
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(Error::blocked("Parent traversal '..' is not permitted"));
    }
    let expanded = if expanded.is_absolute() {
        expanded
    } else {
        env::current_dir()
            .map_err(|e| Error::io("Resolve current directory", &e))?
            .join(expanded)
    };
    if expanded.to_str().is_none() || expanded.to_string_lossy().chars().any(char::is_control) {
        return Err(Error::invalid(
            "Paths must be UTF-8 without control characters",
        ));
    }
    Ok(expanded
        .components()
        .filter(|c| !matches!(c, Component::CurDir))
        .collect())
}

pub fn check_no_links(path: &Path) -> Result<()> {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component);
        // A Windows prefix alone (especially \\?\C:) is not a rooted path.
        // Inspect it only after RootDir has completed the drive/UNC root.
        if matches!(component, Component::Prefix(_)) {
            continue;
        }
        match fs::symlink_metadata(&current) {
            Ok(metadata) if is_link_like(&metadata) => {
                return Err(Error::blocked(
                    "Symbolic links and reparse points are not supported in root/state paths",
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => return Err(Error::io("Inspect path components", &e)),
        }
    }
    Ok(())
}

/// Canonicalize the existing ancestor of a possibly absent state directory.
/// This keeps Windows verbatim prefixes consistent with canonical project roots.
/// It never creates the missing suffix.
pub fn canonical_location(path: &Path) -> Result<PathBuf> {
    let absolute = absolute(path)?;
    check_no_links(&absolute)?;
    let mut ancestor = absolute.as_path();
    while !ancestor.exists() {
        ancestor = ancestor
            .parent()
            .ok_or_else(|| Error::invalid("No existing ancestor for state directory"))?;
    }
    let suffix = absolute.strip_prefix(ancestor).expect("ancestor prefix");
    let canonical =
        fs::canonicalize(ancestor).map_err(|e| Error::io("Resolve state ancestor", &e))?;
    Ok(canonical.join(suffix))
}

pub fn existing_directory(path: &Path) -> Result<PathBuf> {
    let path = absolute(path)?;
    check_no_links(&path)?;
    let meta = fs::metadata(&path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            Error::new(
                ErrorCode::NotFound,
                "Project directory does not exist; create it explicitly first",
            )
        } else {
            Error::io("Inspect project directory", &e)
        }
    })?;
    if !meta.is_dir() {
        return Err(Error::invalid("Project root must be a directory"));
    }
    fs::canonicalize(&path).map_err(|e| Error::io("Canonicalize project directory", &e))
}

/// Read-only preflight, including before the Git destination exists.
pub(crate) fn check_coordinator(private: &Path, git: &Path, state: &Path) -> Result<()> {
    if crate::sync::FILE_SYNC_SUPPORTED {
        let shared = crate::sync::coordination::Coordinator::location()?;
        if [private, git, state].iter().any(|p| overlaps(p, &shared)) {
            return Err(Error::blocked("Project/state overlaps the shared sync coordinator. Use separate roots; for an existing invalid Pair, remove its registration and add it again with valid roots (no project files are removed)"));
        }
    }
    Ok(())
}

pub fn validate_pair_roots(
    private: &Path,
    git: &Path,
    state_dir: &Path,
) -> Result<(PathBuf, PathBuf)> {
    let private = existing_directory(private)?;
    let git = existing_directory(git)?;
    check_coordinator(&private, &git, state_dir)?;
    if overlaps(&private, &git) {
        return Err(Error::blocked(
            "Private and Git roots must be separate and cannot contain each other",
        ));
    }
    if overlaps(&private, state_dir) || overlaps(&git, state_dir) {
        return Err(Error::blocked(
            "The state directory must be separate from both project roots",
        ));
    }
    for parent in private.ancestors() {
        match fs::symlink_metadata(parent.join(".git")) {
            Ok(_) => return Err(Error::blocked("Private root is inside a Git repository")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(Error::io("Inspect private Git ancestry", &e)),
        }
    }
    // Also catches bare repos, whose root does not contain a .git entry.
    match git_probe(Some(&private), &["rev-parse", "--absolute-git-dir"]) {
        Ok(_) => return Err(Error::blocked("Private root is managed by Git")),
        Err(error) if error.code == ErrorCode::GitFailed => {} // Expected outside a repository.
        Err(error) => return Err(error),
    }
    let metadata = fs::symlink_metadata(git.join(".git")).map_err(|_| {
        Error::new(ErrorCode::UnsupportedRepository, "Git root must be an initialized ordinary working tree (not a bare repo or subdirectory)")
    })?;
    if !metadata.is_dir() || is_link_like(&metadata) {
        return Err(Error::new(
            ErrorCode::UnsupportedRepository,
            "Linked worktrees, submodules and linked Git metadata are not supported yet",
        ));
    }
    if git_probe(Some(&git), &["rev-parse", "--is-inside-work-tree"])? != "true" {
        return Err(Error::new(
            ErrorCode::UnsupportedRepository,
            "Expected a non-bare Git working tree",
        ));
    }
    let top = git_probe(Some(&git), &["rev-parse", "--show-toplevel"])?;
    let git_dir = git_probe(Some(&git), &["rev-parse", "--absolute-git-dir"])?;
    let top = existing_directory(Path::new(&top))?;
    let actual_git_dir = existing_directory(Path::new(&git_dir))?;
    if top != git || actual_git_dir != git.join(".git") {
        return Err(Error::new(
            ErrorCode::UnsupportedRepository,
            "Git root or metadata is redirected; select an ordinary repository root",
        ));
    }
    // A malformed private probe must not hide a missing dependency: git validation above is mandatory.
    check_nested_repositories(&private)?;
    check_nested_repositories(&git)?;
    Ok((private, git))
}

pub(crate) fn check_nested_repositories(root: &Path) -> Result<()> {
    let mut walker = WalkDir::new(root).follow_links(false).into_iter();
    while let Some(entry) = walker.next() {
        let entry =
            entry.map_err(|_| Error::blocked("Project tree could not be completely inspected"))?;
        if entry.depth() == 0 {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if name == ".git" {
            if entry.depth() > 1 {
                return Err(Error::new(
                    ErrorCode::UnsupportedRepository,
                    "Nested repositories in the inspected tree are not supported",
                ));
            }
            if entry.file_type().is_dir() {
                walker.skip_current_dir();
            }
        } else if is_local_component(&name) || is_internal_component(&name) {
            if entry.file_type().is_dir() {
                walker.skip_current_dir();
            }
        } else if entry.file_type().is_dir() {
            let meta = fs::symlink_metadata(entry.path())
                .map_err(|e| Error::io("Inspect project entry", &e))?;
            if is_link_like(&meta) {
                walker.skip_current_dir();
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn containment_uses_components() {
        assert!(!overlaps(
            Path::new("/work/app"),
            Path::new("/work/application")
        ));
        assert!(overlaps(Path::new("/work/app"), Path::new("/work/app/src")));
    }

    #[test]
    fn missing_root_is_not_created() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("missing");
        assert!(existing_directory(&path).is_err());
        assert!(!path.exists());
        assert!(absolute(Path::new("foo/../bar")).is_err());
    }
}
