use crate::Result;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use rustix::fs::{fstat, open, openat, statat, AtFlags, Dir, FileType, Mode, OFlags, Stat, CWD};
use rustix::io::Errno;
use std::{
    fs::File,
    io::Read,
    os::fd::{AsFd, OwnedFd},
    path::Path,
};

pub(crate) const STATE: &str = ".onedp";
pub(crate) const CONFIG: &str = "onedp.json";
const MAX_IGNORE_FILE: u64 = 1 << 20;
const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
const REGULAR: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC);

#[derive(Default)]
pub(crate) struct Filter {
    pub exclude: Vec<String>,
    pub include: Vec<String>,
    pub check_secrets: bool,
    pub allow_secrets: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Decision {
    Track,
    Ignore,
    ExplicitAllow,
}

struct Matchers {
    git_exclude: Option<Gitignore>,
    config_exclude: Option<Gitignore>,
    config_include: Option<Gitignore>,
    gitignore: Vec<Gitignore>,
    onedpignore: Vec<Gitignore>,
}

impl Matchers {
    fn new(root: &OwnedFd, filter: &Filter) -> Result<Self> {
        Ok(Self {
            git_exclude: load_git_exclude(root)?,
            config_exclude: build_patterns("", &filter.exclude)?,
            config_include: build_patterns("", &filter.include)?,
            gitignore: Vec::new(),
            onedpignore: Vec::new(),
        })
    }

    fn decide(&self, path: &str, is_dir: bool) -> Decision {
        let rel = Path::new(path);
        if let Some(m) = &self.config_include {
            if m.matched(rel, is_dir).is_ignore() {
                return Decision::ExplicitAllow;
            }
        }
        if let Some(m) = &self.config_exclude {
            let matched = m.matched(rel, is_dir);
            if matched.is_ignore() {
                return Decision::Ignore;
            }
            if matched.is_whitelist() {
                return Decision::Track;
            }
        }
        for m in self.onedpignore.iter().rev() {
            let matched = m.matched(rel, is_dir);
            if matched.is_ignore() {
                return Decision::Ignore;
            }
            if matched.is_whitelist() {
                return Decision::ExplicitAllow;
            }
        }
        for m in self.gitignore.iter().rev() {
            let matched = m.matched(rel, is_dir);
            if matched.is_ignore() {
                return Decision::Ignore;
            }
            if matched.is_whitelist() {
                return Decision::Track;
            }
        }
        if let Some(m) = &self.git_exclude {
            if m.matched(rel, is_dir).is_ignore() {
                return Decision::Ignore;
            }
        }
        Decision::Track
    }
}

pub(crate) fn directory(path: &Path) -> Result<OwnedFd> {
    Ok(open(path, DIRECTORY, Mode::empty())?)
}

pub(crate) fn reserved(name: &str) -> bool {
    reserved_bytes(name.as_bytes())
}

fn reserved_bytes(name: &[u8]) -> bool {
    name.eq_ignore_ascii_case(STATE.as_bytes()) || name.eq_ignore_ascii_case(b".git")
}

pub(crate) fn valid_path(path: &str) -> bool {
    path.split('/')
        .all(|name| !name.is_empty() && name != "." && name != ".." && !reserved(name))
}

pub(crate) fn marked(path: &Path) -> Result<bool> {
    marked_at(CWD, path)
}

pub(crate) fn legacy(path: &Path) -> Result<bool> {
    legacy_at(CWD, path)
}

pub(crate) fn visit(
    root: &Path,
    filter: &Filter,
    mut visit_file: impl FnMut(&str, File, bool) -> Result<()>,
) -> Result<()> {
    let dir = directory(root)?;
    let mut matchers = Matchers::new(&dir, filter)?;
    walk(&dir, "", 0, filter, &mut matchers, &mut visit_file)
}

fn walk(
    dir: &OwnedFd,
    prefix: &str,
    depth: usize,
    filter: &Filter,
    matchers: &mut Matchers,
    visit_file: &mut impl FnMut(&str, File, bool) -> Result<()>,
) -> Result<()> {
    if depth > 64 {
        return Err(format!("directory nesting exceeds 64 levels at {prefix:?}").into());
    }
    let pushed_git = if let Some(m) = load_ignore_file(dir, ".gitignore", prefix)? {
        matchers.gitignore.push(m);
        true
    } else {
        false
    };
    let pushed_onedp = if let Some(m) = load_ignore_file(dir, ".onedpignore", prefix)? {
        matchers.onedpignore.push(m);
        true
    } else {
        false
    };

    let result = walk_entries(dir, prefix, depth, filter, matchers, visit_file);

    if pushed_onedp {
        matchers.onedpignore.pop();
    }
    if pushed_git {
        matchers.gitignore.pop();
    }
    result
}

fn walk_entries(
    dir: &OwnedFd,
    prefix: &str,
    depth: usize,
    filter: &Filter,
    matchers: &mut Matchers,
    visit_file: &mut impl FnMut(&str, File, bool) -> Result<()>,
) -> Result<()> {
    for entry in Dir::read_from(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if matches!(name.to_bytes(), b"." | b"..") || reserved_bytes(name.to_bytes()) {
            continue;
        }
        let observed = statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
        let kind = FileType::from_raw_mode(observed.st_mode);
        if !matches!(kind, FileType::Directory | FileType::RegularFile) {
            continue;
        }
        let name_str = name
            .to_str()
            .map_err(|_| "pipeline file names must be UTF-8")?;
        let path = if prefix.is_empty() {
            name_str.to_owned()
        } else {
            format!("{prefix}/{name_str}")
        };
        let is_dir = kind == FileType::Directory;
        let decision = matchers.decide(&path, is_dir);
        if decision == Decision::Ignore {
            continue;
        }

        if is_dir {
            let child = openat(dir, name, DIRECTORY, Mode::empty())?;
            verify_open(&child, &observed, &path)?;
            let relative = Path::new(".");
            if !marked_at(&child, relative)? && !legacy_at(&child, relative)? {
                walk(&child, &path, depth + 1, filter, matchers, visit_file)?;
            }
        } else {
            if filter.check_secrets
                && !filter.allow_secrets
                && decision != Decision::ExplicitAllow
                && is_likely_secret(&path)
            {
                return Err(crate::AppError::refused(format!(
                    "refusing to snapshot likely secret {path:?}; add it to .gitignore or .onedpignore, allow it in onedp.json \"include\", or pass --allow-secret"
                ))
                .into());
            }
            let child = openat(dir, name, REGULAR, Mode::empty())?;
            let current = verify_open(&child, &observed, &path)?;
            visit_file(&path, File::from(child), current.st_mode & 0o111 != 0)?;
        }
    }
    Ok(())
}

pub(crate) fn is_likely_secret(rel_path: &str) -> bool {
    let name = rel_path.rsplit('/').next().unwrap_or(rel_path);
    let lower = name.to_ascii_lowercase();
    if lower == ".env"
        || (lower.starts_with(".env.")
            && !matches!(
                lower.as_str(),
                ".env.example" | ".env.sample" | ".env.template"
            ))
    {
        return true;
    }
    if matches!(
        lower.as_str(),
        ".npmrc" | ".pypirc" | ".netrc" | "credentials.json"
    ) {
        return true;
    }
    if (lower.contains("service-account") || lower.contains("service_account"))
        && lower.ends_with(".json")
    {
        return true;
    }
    if !lower.ends_with(".pub")
        && (matches!(
            lower.as_str(),
            "id_rsa" | "id_ed25519" | "id_ecdsa" | "id_dsa"
        ) || lower.starts_with("id_rsa.")
            || lower.starts_with("id_ed25519.")
            || lower.starts_with("id_ecdsa.")
            || lower.starts_with("id_dsa."))
    {
        return true;
    }
    matches!(
        lower.rsplit_once('.').map(|(_, ext)| ext),
        Some("pem" | "key" | "p12" | "pfx" | "jks" | "keystore" | "kdbx")
    )
}

fn git_metadata(dir: &OwnedFd, name: &str) -> Result<Option<String>> {
    let fd = match openat(dir, name, REGULAR, Mode::empty()) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if FileType::from_raw_mode(fstat(&fd)?.st_mode) != FileType::RegularFile {
        return Err(format!("git metadata {name:?} must be a regular file").into());
    }
    let mut text = String::new();
    File::from(fd)
        .take(MAX_IGNORE_FILE + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > MAX_IGNORE_FILE {
        return Err(format!("git metadata {name:?} exceeds 1 MiB").into());
    }
    text.truncate(text.trim_end_matches(['\r', '\n']).len());
    Ok(Some(text))
}

fn load_git_exclude(root: &OwnedFd) -> Result<Option<Gitignore>> {
    let git_dir = if kind_at(root, Path::new(".git"))? == Some(FileType::RegularFile) {
        let text = git_metadata(root, ".git")?.ok_or("missing .git file")?;
        let target = text
            .strip_prefix("gitdir: ")
            .filter(|path| !path.is_empty())
            .ok_or("invalid .git file: expected 'gitdir: <path>'")?;
        let dir = openat(root, target, DIRECTORY, Mode::empty())?;
        match git_metadata(&dir, "commondir")? {
            Some(common) if !common.is_empty() => {
                openat(&dir, common.as_str(), DIRECTORY, Mode::empty())?
            }
            Some(_) => return Err("invalid git commondir file".into()),
            None => dir,
        }
    } else {
        match openat(root, ".git", DIRECTORY, Mode::empty()) {
            Ok(fd) => fd,
            Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => return Ok(None),
            Err(error) => return Err(error.into()),
        }
    };
    let info_dir = match openat(&git_dir, "info", DIRECTORY, Mode::empty()) {
        Ok(fd) => fd,
        Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    load_ignore_file(&info_dir, "exclude", "")
}

fn load_ignore_file(dir: &OwnedFd, name: &str, anchor: &str) -> Result<Option<Gitignore>> {
    let fd = match openat(dir, name, REGULAR, Mode::empty()) {
        Ok(fd) => fd,
        Err(Errno::NOENT | Errno::LOOP | Errno::ISDIR) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let stat = fstat(&fd)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Ok(None);
    }
    if stat.st_size as u64 > MAX_IGNORE_FILE {
        return Err(format!("ignore file {name:?} exceeds 1 MiB").into());
    }
    let mut text = String::new();
    File::from(fd).read_to_string(&mut text)?;
    let lines: Vec<String> = text.lines().map(str::to_owned).collect();
    build_patterns(anchor, &lines)
}

fn build_patterns(anchor: &str, patterns: &[String]) -> Result<Option<Gitignore>> {
    if patterns.is_empty() {
        return Ok(None);
    }
    let mut builder = GitignoreBuilder::new(anchor);
    for line in patterns {
        builder.add_line(None, line)?;
    }
    Ok(Some(builder.build()?))
}

fn verify_open(fd: impl AsFd, observed: &Stat, path: &str) -> Result<Stat> {
    let current = fstat(fd)?;
    if observed.st_dev != current.st_dev
        || observed.st_ino != current.st_ino
        || FileType::from_raw_mode(observed.st_mode) != FileType::from_raw_mode(current.st_mode)
    {
        return Err(format!("file changed during traversal: {path:?}").into());
    }
    Ok(current)
}

fn kind_at(dir: impl AsFd, path: &Path) -> Result<Option<FileType>> {
    match statat(dir, path, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => Ok(Some(FileType::from_raw_mode(stat.st_mode))),
        Err(Errno::NOENT) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn marked_at(dir: impl AsFd, path: &Path) -> Result<bool> {
    Ok(kind_at(dir, &path.join(STATE))?.is_some())
}

fn legacy_at(dir: impl AsFd, path: &Path) -> Result<bool> {
    Ok(
        kind_at(&dir, &path.join("catalog.sqlite3"))? == Some(FileType::RegularFile)
            && kind_at(&dir, &path.join("objects"))? == Some(FileType::Directory),
    )
}
