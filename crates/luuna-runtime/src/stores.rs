//! The project store resolver: the one place that decides which component
//! store a project's requests reach.
//!
//! The mode is read from `<data_dir>/projects/<id>/store.json` on every
//! resolution (no file means runtime). Runtime mode resolves to the managed
//! workspace under the data directory, exactly as before. A repository or both
//! file must name a repository registered for the project, otherwise it is
//! refused. Repository mode resolves to that repository's registered checkout,
//! whose `.luuna/<component>` stores are used as they are (ADR 0061); the
//! checkout is re-checked on every resolution. Both mode is still refused, and
//! a store file that cannot be used is never treated as runtime: all of these
//! refuse before any component data is read or written. User memory belongs to
//! no project and always lives in the single runtime user store. The only
//! file I/O here is reading the checkout's metadata; luuna_storage reads the
//! mode file.
use crate::{internal, not_found, ApiError, AppState};
use axum::http::StatusCode;
use luuna_domain::{valid_project_id, StoreMode};
use luuna_storage::StorageError;
use std::path::{Component, Path, PathBuf};

pub use luuna_components::StoreRoot;

/// Why a project's component store cannot be resolved.
#[derive(Debug, Clone, PartialEq)]
pub enum StoreRefusal {
    /// The id is not a valid project id, so no path is formed from it.
    InvalidProject,
    /// The recorded mode is not available in this version.
    NotAvailable(StoreMode),
    /// The registered checkout cannot hold a repository store: it is not an
    /// absolute real directory, a path element is a link, it is not a main
    /// checkout with its own `.git` directory, its `.luuna` is not a real
    /// directory, or it overlaps the data directory.
    UnusableCheckout,
}

impl std::fmt::Display for StoreRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreRefusal::InvalidProject => f.write_str("project id is not valid"),
            StoreRefusal::NotAvailable(mode) => write!(
                f,
                "the {} store mode is not available in this version; only the runtime store is",
                mode.name()
            ),
            StoreRefusal::UnusableCheckout => {
                f.write_str("the registered checkout cannot hold a repository store")
            }
        }
    }
}

impl std::error::Error for StoreRefusal {}

/// The component store for `project_id` in `mode`, under `data_dir`. Runtime
/// mode forms a path and touches nothing. Repository mode needs the
/// registered checkout of the repository the mode names, and checks it with
/// [`check_checkout`]; without one it is refused.
pub fn resolve_project_store(
    data_dir: &Path,
    project_id: &str,
    mode: &StoreMode,
    checkout: Option<&Path>,
) -> Result<StoreRoot, StoreRefusal> {
    if !valid_project_id(project_id) {
        return Err(StoreRefusal::InvalidProject);
    }
    match mode {
        StoreMode::Runtime => Ok(StoreRoot::Managed(
            data_dir
                .join("components")
                .join("projects")
                .join(project_id),
        )),
        StoreMode::Repository { .. } => {
            let checkout = checkout.ok_or(StoreRefusal::UnusableCheckout)?;
            check_checkout(checkout, data_dir)?;
            Ok(StoreRoot::Checkout(checkout.to_owned()))
        }
        StoreMode::Both { .. } => Err(StoreRefusal::NotAvailable(mode.clone())),
    }
}

/// Synchronous checks of a registered checkout, repeated on every
/// resolution: an absolute path with no `..`; every element a real directory
/// (no link or reparse point); `<root>/.git` a directory, so a linked worktree
/// or gitfile checkout is refused; `<root>/.luuna`, when present, a real
/// directory; and neither the checkout nor the data directory inside the
/// other. No git process runs and nothing is written.
pub fn check_checkout(checkout: &Path, data_dir: &Path) -> Result<(), StoreRefusal> {
    if !checkout.is_absolute() {
        return Err(StoreRefusal::UnusableCheckout);
    }
    let mut current = PathBuf::new();
    for part in checkout.components() {
        if matches!(part, Component::ParentDir) {
            return Err(StoreRefusal::UnusableCheckout);
        }
        current.push(part);
        if !real_directory(&current) {
            return Err(StoreRefusal::UnusableCheckout);
        }
    }
    if !real_directory(&checkout.join(".git")) {
        return Err(StoreRefusal::UnusableCheckout);
    }
    match std::fs::symlink_metadata(checkout.join(".luuna")) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        _ if real_directory(&checkout.join(".luuna")) => {}
        _ => return Err(StoreRefusal::UnusableCheckout),
    }
    let canonical = |path: &Path| {
        std::fs::canonicalize(path)
            .map(|path| luuna_git::strip_verbatim_prefix(&path))
            .map_err(|_| StoreRefusal::UnusableCheckout)
    };
    let (root, data) = (canonical(checkout)?, canonical(data_dir)?);
    if root.starts_with(&data) || data.starts_with(&root) {
        return Err(StoreRefusal::UnusableCheckout);
    }
    Ok(())
}

/// Store folders of the components' upstream tools (Seeds, Mulch, Canopy).
/// A component's own `init` moves such a folder to `.luuna/<component>` and
/// rewrites ignore files, so the runtime never initialises a checkout store
/// while one is present, and a new project does not default to that checkout
/// (ADR 0067).
pub(crate) const LEGACY_STORES: [(&str, &str); 3] = [
    ("missions", ".seeds"),
    ("atlas", ".mulch"),
    ("beacon", ".canopy"),
];

/// The first upstream store folder present in `checkout`, as (component,
/// folder). Anything at that path counts, even a link.
pub(crate) fn legacy_store(checkout: &Path) -> Option<(&'static str, &'static str)> {
    LEGACY_STORES
        .into_iter()
        .find(|(_, folder)| std::fs::symlink_metadata(checkout.join(folder)).is_ok())
}

/// Most entries and folder depth looked through in a checkout component store.
pub(crate) const TREE_MAX_ENTRIES: usize = 100_000;
pub(crate) const TREE_MAX_DEPTH: usize = 32;

/// Whether a checkout's `.luuna/<component>` store is usable: a real folder
/// whose `config.yaml` is a regular file and which holds no link, junction or
/// special file anywhere below it, so nothing the component reads or writes
/// can lead outside the checkout. A store too large to look through counts
/// as unusable.
pub fn checkout_component_usable(checkout: &Path, component: &str) -> bool {
    fn walk(dir: &Path, depth: usize, seen: &mut usize) -> bool {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        for entry in entries {
            *seen += 1;
            let Ok(entry) = entry else { return false };
            let path = entry.path();
            if *seen > TREE_MAX_ENTRIES {
                return false;
            }
            if real_directory(&path) {
                if depth >= TREE_MAX_DEPTH || !walk(&path, depth + 1, seen) {
                    return false;
                }
            } else if !real_file(&path) {
                return false;
            }
        }
        true
    }
    let store = checkout.join(".luuna").join(component);
    real_directory(&checkout.join(".luuna"))
        && real_directory(&store)
        && real_file(&store.join("config.yaml"))
        && walk(&store, 0, &mut 0)
}

fn unlinked(metadata: &std::fs::Metadata) -> bool {
    let link = metadata.file_type().is_symlink();
    #[cfg(windows)]
    let link = {
        use std::os::windows::fs::MetadataExt;
        link || metadata.file_attributes() & 0x400 != 0
    };
    !link
}

fn real_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| unlinked(&metadata) && metadata.is_file())
}

fn real_directory(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| {
        let link = metadata.file_type().is_symlink();
        #[cfg(windows)]
        let link = {
            use std::os::windows::fs::MetadataExt;
            link || metadata.file_attributes() & 0x400 != 0
        };
        !link && metadata.is_dir()
    })
}

/// The single user-scope memory store, whatever any project's mode is.
pub fn user_store_path(data_dir: &Path) -> PathBuf {
    data_dir.join("components").join("user")
}

/// The component store of a registered project, checked in this order: an
/// invalid or unregistered id is not found; a store file that cannot be used
/// is refused; a repository named by the file that is not registered for the
/// project is refused; both mode is refused; in repository mode, a registered
/// checkout that fails [`check_checkout`] is refused. A refusal never falls
/// back to the runtime store. The checkout path always comes from the
/// registration, so a rebind moves the store with it.
pub(crate) fn project_store(state: &AppState, project_id: &str) -> Result<StoreRoot, ApiError> {
    if !valid_project_id(project_id) {
        return Err(not_found());
    }
    state
        .store
        .lock()
        .map_err(internal)?
        .get_project(project_id)
        .map_err(internal)?
        .ok_or_else(not_found)?;
    let mode = match luuna_storage::read_project_store_mode(&state.config.data_dir, project_id) {
        Ok(mode) => mode,
        // The file exists but its place or contents cannot be trusted; the
        // contents are refused by the domain parser, everything else by
        // storage. Neither message carries a path or file content.
        Err(error @ (StorageError::Invalid(_) | StorageError::Domain(_))) => {
            eprintln!("luuna-runtime: project {project_id} store mode file refused: {error}");
            return Err(ApiError(
                StatusCode::CONFLICT,
                "This project's store mode file in the data directory cannot be used; fix or remove it. No component data was read or written".into(),
            ));
        }
        Err(error) => return Err(internal(error)),
    };
    let mut checkout = None;
    if let Some(name) = mode.repository() {
        // The guard is a temporary of this statement and is dropped before
        // anything else is locked.
        let registrations = state
            .store
            .lock()
            .map_err(internal)?
            .repositories(project_id)
            .map_err(internal)?;
        let Some(registration) = registrations.into_iter().find(|r| r.repository_id == name) else {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "This project's store mode file names a repository that is not registered for this project; fix or remove the file. No component data was read or written".into(),
            ));
        };
        checkout = Some(PathBuf::from(registration.local_path));
    }
    match resolve_project_store(
        &state.config.data_dir,
        project_id,
        &mode,
        checkout.as_deref(),
    ) {
        Ok(store) => Ok(store),
        Err(StoreRefusal::InvalidProject) => Err(not_found()),
        Err(StoreRefusal::UnusableCheckout) => Err(ApiError(
            StatusCode::CONFLICT,
            "This project's store mode is 'repository', but that repository's registered checkout cannot hold its stores: it must be a main checkout with a .git directory, without links, outside the data directory. No component data was read or written".into(),
        )),
        Err(StoreRefusal::NotAvailable(mode)) => Err(ApiError(
            StatusCode::CONFLICT,
            format!(
                "This project's component store mode is '{}'; only the runtime and repository stores are available in this version. No component data was read or written",
                mode.name()
            ),
        )),
    }
}

/// The user-scope memory store of this runtime.
pub(crate) fn user_store(state: &AppState) -> StoreRoot {
    StoreRoot::Managed(user_store_path(&state.config.data_dir))
}

/// Component commands that change a store; only these are followed by a
/// commit (ADR 0068). A change another command made is picked up by the next
/// commit.
pub(crate) const WRITES: [&str; 9] = [
    "create", "update", "block", "close", "add", "record", "edit", "delete", "schema",
];

/// Whether a checkout at `head` is still at a plan's `base` (ADR 0068, 0077):
/// the same commit, or `base` followed only by commits that change `.luuna/`
/// (Luuna's own store commits, or a component `sync`). Those carry tickets,
/// memory and prompts, never code the plan has not seen, so they must not
/// force a re-confirmed manifest and a new plan. Anything else, or a git
/// failure, is a moved HEAD.
pub(crate) async fn at_planned_base(state: &AppState, root: &Path, base: &str, head: &str) -> bool {
    if head == base {
        return true;
    }
    if base.is_empty() {
        return false;
    }
    state
        .git
        .store_only_since(root, base, head)
        .await
        .unwrap_or(false)
}

/// One commit at a time across the runtime, so two store changes never race
/// on the same branch.
static COMMITS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// After a component write to a checkout store, commit `.luuna/` to the
/// checkout's current branch (ADR 0068). A failure is logged and never fails
/// the component call: the change is already on disk and the next commit
/// carries it. `command` of `None` is an explicit commit (component enable).
pub(crate) async fn commit_checkout_store(
    state: &AppState,
    store: &StoreRoot,
    component: &str,
    command: Option<&str>,
) {
    if !state.store_auto_commit || !store.is_checkout() {
        return;
    }
    if command.is_some_and(|command| !WRITES.contains(&command)) {
        return;
    }
    let summary = match command {
        Some(command) => format!("{component} {command}"),
        None => component.to_owned(),
    };
    let message = format!(
        "luuna: {summary}\n\nRecorded by Luuna in .luuna/ (ADR 0068). Set LUUNA_STORE_AUTO_COMMIT=0 to stop these commits."
    );
    let _guard = COMMITS.lock().await;
    match state.git.commit_store(store.path(), &message).await {
        Ok(luuna_git::StoreCommit::Busy) => eprintln!(
            "luuna-runtime: .luuna changes left uncommitted: a merge, rebase or similar is in progress in the checkout"
        ),
        Ok(_) => {}
        Err(error) => eprintln!("luuna-runtime: .luuna changes left uncommitted: {error}"),
    }
}

/// Run a read-only git command in `root` and return its trimmed stdout, or
/// `None` when it fails or times out.
async fn git_read(state: &AppState, root: &Path, args: &[&str]) -> Option<String> {
    let run = tokio::process::Command::new(&state.config.git_program)
        .arg("-C")
        .arg(root)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(std::time::Duration::from_secs(30), run).await {
        Ok(Ok(output)) if output.status.success() => {
            Some(String::from_utf8_lossy(&output.stdout).trim().to_owned())
        }
        _ => None,
    }
}

/// Whether `base` is `head` or an ancestor of it. A git failure is `false`.
pub(crate) async fn is_ancestor(state: &AppState, root: &Path, base: &str, head: &str) -> bool {
    !base.is_empty()
        && (base == head
            || git_read(state, root, &["merge-base", "--is-ancestor", base, head])
                .await
                .is_some())
}

/// Whether `base` has definitely left the local branch `branch`: the branch
/// resolves and git answers that `base` is not its ancestor, as when a squash
/// merge replaced the commit (luuna-5971). Any git failure, a missing branch
/// or a timeout answers no, so only a definite answer abandons work.
pub(crate) async fn left_branch(state: &AppState, root: &Path, base: &str, branch: &str) -> bool {
    if base.is_empty() || branch.is_empty() {
        return false;
    }
    let tip = format!("refs/heads/{branch}^{{commit}}");
    let Some(tip) = git_read(state, root, &["rev-parse", "--verify", "--quiet", &tip]).await else {
        return false;
    };
    let run = tokio::process::Command::new(&state.config.git_program)
        .arg("-C")
        .arg(root)
        .args(["merge-base", "--is-ancestor", base, &tip])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .status();
    // Exit 1 is git's "not an ancestor"; 128 (an unknown commit) and every
    // other failure decide nothing.
    matches!(
        tokio::time::timeout(std::time::Duration::from_secs(30), run).await,
        Ok(Ok(status)) if status.code() == Some(1)
    )
}

/// How far back [`store_base`] walks Luuna's own store commits.
const STORE_WALK_LIMIT: usize = 1000;

/// The code commit under `head`: `head` walked back along its first parents
/// past commits that change only `.luuna/` (Luuna's store commits, ADR 0068,
/// or a component `sync`), never past `stop`. Every commit skipped carries
/// tickets, memory and prompts only, so the code at the result is the code at
/// `head` (ADR 0077). A git failure stops the walk where it is.
pub(crate) async fn store_base(
    state: &AppState,
    root: &Path,
    head: &str,
    stop: Option<&str>,
) -> String {
    if stop == Some(head) {
        return head.to_owned();
    }
    let range = match stop {
        Some(stop) => format!("{stop}..{head}"),
        None => head.to_owned(),
    };
    let limit = format!("--max-count={STORE_WALK_LIMIT}");
    let Some(listed) = git_read(state, root, &["rev-list", "--first-parent", &limit, &range]).await
    else {
        return head.to_owned();
    };
    let commits: Vec<&str> = listed.lines().filter(|line| !line.is_empty()).collect();
    let mut base = head.to_owned();
    for (index, commit) in commits.iter().enumerate() {
        let parent = match (commits.get(index + 1), stop) {
            (Some(parent), _) => (*parent).to_owned(),
            (None, Some(stop)) => stop.to_owned(),
            (None, None) => match git_read(
                state,
                root,
                &["rev-parse", "--verify", "-q", &format!("{commit}^")],
            )
            .await
            {
                Some(parent) => parent,
                None => break,
            },
        };
        if matches!(
            state.git.store_only_since(root, &parent, head).await,
            Ok(true)
        ) {
            base = parent;
        } else {
            break;
        }
    }
    base
}

/// The canonical current base of a repository for a new plan (ADR 0090
/// amendment, luuna-7ac0): the registered checkout's HEAD, walked back past
/// Luuna's store-only commits but never past the base the manifest was
/// confirmed at. HEAD must be on the manifest's default branch and descend
/// from the confirmed base; otherwise the refusal says why, and re-confirming
/// the manifest is the way on.
///
/// One exception needs no re-confirmation (luuna-154a): a confirmed base that
/// never reached origin's default branch, because its pull request was
/// squash-merged, is rebound to the commit HEAD shares with
/// `origin/<default branch>` (see [`squash_merged_base`]). The second value is
/// that rebound base, for the caller to record on the manifest.
pub(crate) async fn current_base(
    state: &AppState,
    root: &Path,
    branch: Option<&str>,
    head: &str,
    default_branch: &str,
    confirmed: &str,
) -> Result<(String, Option<String>), String> {
    if branch != Some(default_branch) {
        return Err(format!(
            "the checkout is {} and not on the manifest's default branch {default_branch}; switch it back to {default_branch}, or re-confirm the manifest",
            match branch {
                Some(branch) => format!("on branch {branch}"),
                None => "at a detached HEAD".to_owned(),
            }
        ));
    }
    if confirmed.is_empty() {
        return Err("the manifest recorded no base commit for this repository".to_owned());
    }
    if is_ancestor(state, root, confirmed, head).await {
        return Ok((store_base(state, root, head, Some(confirmed)).await, None));
    }
    match squash_merged_base(state, root, head, default_branch, confirmed).await {
        Some(rebound) => Ok((
            store_base(state, root, head, Some(&rebound)).await,
            Some(rebound),
        )),
        None => Err(format!(
            "HEAD {head} does not descend from the base {confirmed} the manifest was confirmed at (history was rewritten); re-confirm the manifest"
        )),
    }
}

/// Where a confirmed base that HEAD no longer descends from was merged
/// (luuna-154a). Pull requests are squash-merged, so a manifest confirmed at a
/// local commit loses its base once local main follows origin: the commit
/// never reached `origin/<default_branch>`, and its change arrived there as a
/// new commit. When `origin/<default_branch>` is known, does not contain the
/// confirmed base, and shares history with HEAD, the base moves to their
/// merge base: a commit on origin that HEAD descends from. A confirmed base
/// that is on origin but not under HEAD was rewritten locally, and without
/// an `origin/<default_branch>` nothing tells a squash merge from a rewrite;
/// both give `None` and the manifest still needs re-confirming.
pub(crate) async fn squash_merged_base(
    state: &AppState,
    root: &Path,
    head: &str,
    default_branch: &str,
    confirmed: &str,
) -> Option<String> {
    let remote = git_read(
        state,
        root,
        &[
            "rev-parse",
            "--verify",
            "-q",
            &format!("refs/remotes/origin/{default_branch}^{{commit}}"),
        ],
    )
    .await
    .filter(|commit| !commit.is_empty())?;
    if is_ancestor(state, root, confirmed, &remote).await {
        return None;
    }
    git_read(state, root, &["merge-base", head, &remote])
        .await
        .filter(|commit| !commit.is_empty())
}
