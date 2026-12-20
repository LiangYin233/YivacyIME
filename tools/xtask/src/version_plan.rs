use super::versions::{self, Versions};
use semver::Version;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;

const APP_TAG_PREFIX: &str = "app-v";
const ENGINE_TAG_PREFIX: &str = "engine-v";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum BumpLevel {
    Patch,
    Minor,
    Major,
}

impl BumpLevel {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Patch => "patch",
            Self::Minor => "minor",
            Self::Major => "major",
        }
    }

    fn apply(self, version: &Version) -> Version {
        match self {
            Self::Patch => Version::new(version.major, version.minor, version.patch + 1),
            Self::Minor => Version::new(version.major, version.minor + 1, 0),
            Self::Major => Version::new(version.major + 1, 0, 0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlanMode {
    Release,
    PreparePr,
    Noop,
}

impl PlanMode {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Release => "release",
            Self::PreparePr => "prepare_pr",
            Self::Noop => "noop",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OutputFormat {
    Text,
    Json,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PathGroup {
    Engine,
    App,
    SharedLock,
    Ignored,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CommitKind {
    Feat,
    Fix,
    Perf,
    Refactor,
    Revert,
    Other,
}

impl CommitKind {
    fn from_type(kind: &str) -> Self {
        match kind {
            "feat" => Self::Feat,
            "fix" => Self::Fix,
            "perf" => Self::Perf,
            "refactor" => Self::Refactor,
            "revert" => Self::Revert,
            _ => Self::Other,
        }
    }

    fn bump_level(self, breaking: bool, current_major: u64) -> Option<BumpLevel> {
        if breaking {
            return Some(if current_major == 0 {
                BumpLevel::Minor
            } else {
                BumpLevel::Major
            });
        }
        match self {
            Self::Feat => Some(BumpLevel::Minor),
            Self::Fix | Self::Perf | Self::Refactor | Self::Revert => Some(BumpLevel::Patch),
            Self::Other => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RawCommit {
    short_hash: String,
    subject: String,
    body: String,
    files: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CommitEntry {
    short_hash: String,
    kind: CommitKind,
    scope: Option<String>,
    breaking: bool,
    description: String,
    touches_engine: bool,
    touches_app: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct PlanOverrides {
    app: Option<Version>,
    engine: Option<Version>,
}

struct TagBaseline {
    app_tagged: bool,
    engine_tagged: bool,
    latest_app_tag: String,
    latest_engine_tag: String,
}

struct ChangelogInput<'a> {
    current: &'a Versions,
    target_app: &'a Version,
    target_engine: &'a Version,
    app_changed: bool,
    engine_changed: bool,
    app_auto_bumped_by_engine: bool,
    app_entries: &'a [CommitEntry],
    engine_entries: &'a [CommitEntry],
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ReleasePlan {
    mode: PlanMode,
    current_app: Version,
    current_engine: Version,
    app_tagged: bool,
    engine_tagged: bool,
    latest_app_tag: String,
    latest_engine_tag: String,
    missing_tags: Vec<String>,
    next_app: Version,
    next_engine: Version,
    app_bump: Option<BumpLevel>,
    engine_bump: Option<BumpLevel>,
    app_auto_bumped_by_engine: bool,
    pr_title: String,
    release_title: String,
    changelog: String,
}

pub(super) fn run(root: &Path, args: &[String]) -> Result<i32, String> {
    let (format, overrides) = parse_args(args)?;
    let plan = compute_from_repo(root, &overrides)?;
    match format {
        OutputFormat::Json => {
            let output = serde_json::to_string_pretty(&plan.to_json())
                .map_err(|error| format!("could not serialize release plan: {error}"))?;
            println!("{output}");
        }
        OutputFormat::Text => {
            print!("{}", plan.render_text());
        }
    }
    Ok(0)
}

fn parse_args(args: &[String]) -> Result<(OutputFormat, PlanOverrides), String> {
    let mut format = OutputFormat::Text;
    let mut overrides = PlanOverrides::default();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => {
                format = OutputFormat::Json;
                index += 1;
            }
            "--app" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "--app requires an x.x.x version".to_owned())?;
                overrides.app = Some(versions::parse_version(Some(value), "APP")?);
                index += 2;
            }
            "--engine" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "--engine requires an x.x.x version".to_owned())?;
                overrides.engine = Some(versions::parse_version(Some(value), "ENGINE")?);
                index += 2;
            }
            other => {
                return Err(format!(
                    "unsupported version plan flag: {other}; usage: cargo xtask version plan [--json] [--app <x.x.x>] [--engine <x.x.x>]"
                ));
            }
        }
    }
    Ok((format, overrides))
}

fn compute_from_repo(root: &Path, overrides: &PlanOverrides) -> Result<ReleasePlan, String> {
    let current = versions::check(root)?;
    let app_tags = list_semver_tags(root, APP_TAG_PREFIX)?;
    let engine_tags = list_semver_tags(root, ENGINE_TAG_PREFIX)?;

    let baseline = TagBaseline {
        app_tagged: app_tags.contains(&current.app),
        engine_tagged: engine_tags.contains(&current.engine),
        latest_app_tag: resolve_baseline_tag(&app_tags, &current.app, APP_TAG_PREFIX)?,
        latest_engine_tag: resolve_baseline_tag(&engine_tags, &current.engine, ENGINE_TAG_PREFIX)?,
    };

    let app_commits = read_commits_since_tag(root, &baseline.latest_app_tag)?;
    let engine_commits = read_commits_since_tag(root, &baseline.latest_engine_tag)?;

    plan_release(&current, baseline, &app_commits, &engine_commits, overrides)
}

fn plan_release(
    current: &Versions,
    baseline: TagBaseline,
    app_commits: &[RawCommit],
    engine_commits: &[RawCommit],
    overrides: &PlanOverrides,
) -> Result<ReleasePlan, String> {
    let app_entries = collect_entries(app_commits, |entry| entry.touches_app);
    let engine_entries = collect_entries(engine_commits, |entry| entry.touches_engine);

    if !baseline.app_tagged || !baseline.engine_tagged {
        if overrides.app.is_some() || overrides.engine.is_some() {
            return Err(
                "HEAD already has untagged release version(s); publish or tag them before overriding"
                    .to_owned(),
            );
        }
        let mut missing_tags = Vec::new();
        if !baseline.engine_tagged {
            missing_tags.push(format!("{ENGINE_TAG_PREFIX}{}", current.engine));
        }
        if !baseline.app_tagged {
            missing_tags.push(format!("{APP_TAG_PREFIX}{}", current.app));
        }
        let app_auto_bumped =
            !baseline.app_tagged && !baseline.engine_tagged && app_entries.is_empty();
        let changelog = render_changelog(&ChangelogInput {
            current,
            target_app: &current.app,
            target_engine: &current.engine,
            app_changed: !baseline.app_tagged,
            engine_changed: !baseline.engine_tagged,
            app_auto_bumped_by_engine: app_auto_bumped,
            app_entries: &app_entries,
            engine_entries: &engine_entries,
        });
        return Ok(ReleasePlan {
            mode: PlanMode::Release,
            current_app: current.app.clone(),
            current_engine: current.engine.clone(),
            app_tagged: baseline.app_tagged,
            engine_tagged: baseline.engine_tagged,
            latest_app_tag: baseline.latest_app_tag,
            latest_engine_tag: baseline.latest_engine_tag,
            missing_tags,
            next_app: current.app.clone(),
            next_engine: current.engine.clone(),
            app_bump: None,
            engine_bump: None,
            app_auto_bumped_by_engine: app_auto_bumped,
            pr_title: String::new(),
            release_title: format!("Yivacy IME v{}", current.app),
            changelog,
        });
    }

    let mut engine_bump = highest_bump(&engine_entries, current.engine.major);
    let mut app_bump = highest_bump(&app_entries, current.app.major);

    let next_engine = match &overrides.engine {
        Some(target) => {
            if target <= &current.engine {
                return Err(format!(
                    "ENGINE override {target} must be greater than current version {}",
                    current.engine
                ));
            }
            engine_bump = Some(inferred_bump_level(&current.engine, target));
            target.clone()
        }
        None => engine_bump.map_or_else(
            || current.engine.clone(),
            |level| level.apply(&current.engine),
        ),
    };

    let mut app_auto_bumped_by_engine = false;
    let next_app = match &overrides.app {
        Some(target) => {
            if target <= &current.app {
                return Err(format!(
                    "APP override {target} must be greater than current version {}",
                    current.app
                ));
            }
            app_bump = Some(inferred_bump_level(&current.app, target));
            target.clone()
        }
        None => {
            if engine_bump.is_some() && app_bump.is_none() {
                app_bump = Some(BumpLevel::Patch);
                app_auto_bumped_by_engine = true;
            }
            app_bump.map_or_else(|| current.app.clone(), |level| level.apply(&current.app))
        }
    };

    let app_changed = next_app != current.app;
    let engine_changed = next_engine != current.engine;
    let mode = if app_changed || engine_changed {
        PlanMode::PreparePr
    } else {
        PlanMode::Noop
    };

    let pr_title = format_pr_title(
        app_changed.then_some(&next_app),
        engine_changed.then_some(&next_engine),
    );
    let release_title = format!("Yivacy IME v{next_app}");
    let changelog = if mode == PlanMode::PreparePr {
        render_changelog(&ChangelogInput {
            current,
            target_app: &next_app,
            target_engine: &next_engine,
            app_changed,
            engine_changed,
            app_auto_bumped_by_engine,
            app_entries: &app_entries,
            engine_entries: &engine_entries,
        })
    } else {
        String::new()
    };

    Ok(ReleasePlan {
        mode,
        current_app: current.app.clone(),
        current_engine: current.engine.clone(),
        app_tagged: baseline.app_tagged,
        engine_tagged: baseline.engine_tagged,
        latest_app_tag: baseline.latest_app_tag,
        latest_engine_tag: baseline.latest_engine_tag,
        missing_tags: Vec::new(),
        next_app,
        next_engine,
        app_bump,
        engine_bump,
        app_auto_bumped_by_engine,
        pr_title,
        release_title,
        changelog,
    })
}

fn list_semver_tags(root: &Path, prefix: &str) -> Result<BTreeSet<Version>, String> {
    let pattern = format!("{prefix}*");
    let output = super::git(root, &["tag", "--list", &pattern])?;
    let mut tags = BTreeSet::new();
    for line in output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        if let Some(raw) = line.strip_prefix(prefix) {
            if let Ok(version) = versions::parse_version(Some(raw), prefix) {
                tags.insert(version);
            }
        }
    }
    Ok(tags)
}

fn resolve_baseline_tag(
    tags: &BTreeSet<Version>,
    current: &Version,
    prefix: &str,
) -> Result<String, String> {
    if tags.contains(current) {
        return Ok(format!("{prefix}{current}"));
    }
    if let Some(previous) = tags.range(..current).next_back() {
        return Ok(format!("{prefix}{previous}"));
    }
    if let Some(latest) = tags.iter().next_back() {
        return Ok(format!("{prefix}{latest}"));
    }
    Err(format!(
        "no baseline {prefix}* tag found; create one on main first (e.g. `git tag -a {prefix}{current} -m \"Release {prefix}{current}\"`)"
    ))
}

fn read_commits_since_tag(root: &Path, tag: &str) -> Result<Vec<RawCommit>, String> {
    let range = format!("{tag}..HEAD");
    let output = super::git(
        root,
        &[
            "-c",
            "core.quotepath=false",
            "log",
            "--no-merges",
            "--name-only",
            "--format=%x1e%h%x1f%s%x1f%b%x1f",
            &range,
        ],
    )?;
    Ok(parse_git_log(&output))
}

fn parse_git_log(output: &str) -> Vec<RawCommit> {
    let mut commits = Vec::new();
    for record in output.split('\x1e') {
        if record.trim().is_empty() {
            continue;
        }
        let mut fields = record.splitn(4, '\x1f');
        let Some(short_hash) = fields.next().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let subject = fields.next().unwrap_or_default().trim().to_owned();
        let body = fields.next().unwrap_or_default().trim().to_owned();
        let files = fields
            .next()
            .unwrap_or_default()
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect();
        commits.push(RawCommit {
            short_hash: short_hash.to_owned(),
            subject,
            body,
            files,
        });
    }
    commits
}

fn classify_path(path: &str) -> PathGroup {
    let normalized = path.replace('\\', "/");
    let normalized = normalized.strip_prefix("./").unwrap_or(&normalized);

    if normalized.starts_with("engine/") {
        return PathGroup::Engine;
    }
    if normalized.starts_with("app/")
        || normalized.starts_with("assets/")
        || normalized.starts_with("tools/packaging/")
        || normalized.starts_with(".cargo/")
        || matches!(
            normalized,
            "Cargo.toml" | "rust-toolchain.toml" | ".node-version"
        )
    {
        return PathGroup::App;
    }
    if matches!(normalized, "Cargo.lock" | "THIRD_PARTY_LICENSES.txt") {
        return PathGroup::SharedLock;
    }
    PathGroup::Ignored
}

fn parse_commit(raw: &RawCommit) -> Option<CommitEntry> {
    let subject = raw.subject.trim();
    let (header, description) = subject.split_once(':')?;
    let description = description.trim();
    if description.is_empty() {
        return None;
    }

    let (header, header_breaking) = match header.strip_suffix('!') {
        Some(stripped) => (stripped, true),
        None => (header, false),
    };

    let (kind_str, scope) = if let Some((prefix, rest)) = header.split_once('(') {
        let scope = rest.strip_suffix(')')?;
        if scope.is_empty() || scope.contains('(') || scope.contains(')') {
            return None;
        }
        (prefix, Some(scope.to_owned()))
    } else {
        (header, None)
    };

    if kind_str.is_empty() || !kind_str.bytes().all(|byte| byte.is_ascii_lowercase()) {
        return None;
    }
    if kind_str == "chore" && scope.as_deref() == Some("release") {
        return None;
    }

    let body_breaking = raw.body.lines().any(|line| {
        let trimmed = line.trim_start();
        trimmed.starts_with("BREAKING CHANGE:") || trimmed.starts_with("BREAKING-CHANGE:")
    });
    let breaking = header_breaking || body_breaking;

    let mut touches_engine = false;
    let mut touches_direct_app = false;
    let mut touches_shared_lock = false;
    for file in &raw.files {
        match classify_path(file) {
            PathGroup::Engine => touches_engine = true,
            PathGroup::App => touches_direct_app = true,
            PathGroup::SharedLock => touches_shared_lock = true,
            PathGroup::Ignored => {}
        }
    }
    let touches_app = touches_direct_app || (!touches_engine && touches_shared_lock);

    Some(CommitEntry {
        short_hash: raw.short_hash.clone(),
        kind: CommitKind::from_type(kind_str),
        scope,
        breaking,
        description: description.to_owned(),
        touches_engine,
        touches_app,
    })
}

fn collect_entries(
    commits: &[RawCommit],
    predicate: impl Fn(&CommitEntry) -> bool,
) -> Vec<CommitEntry> {
    commits
        .iter()
        .filter_map(parse_commit)
        .filter(|entry| predicate(entry) && entry.kind.bump_level(entry.breaking, 0).is_some())
        .collect()
}

fn highest_bump(entries: &[CommitEntry], current_major: u64) -> Option<BumpLevel> {
    entries
        .iter()
        .filter_map(|entry| entry.kind.bump_level(entry.breaking, current_major))
        .max()
}

fn inferred_bump_level(current: &Version, target: &Version) -> BumpLevel {
    if target.major > current.major {
        BumpLevel::Major
    } else if target.minor > current.minor {
        BumpLevel::Minor
    } else {
        BumpLevel::Patch
    }
}

fn format_pr_title(app: Option<&Version>, engine: Option<&Version>) -> String {
    match (app, engine) {
        (Some(app), Some(engine)) => format!("chore(release): app {app}, engine {engine}"),
        (Some(app), None) => format!("chore(release): app {app}"),
        (None, Some(engine)) => format!("chore(release): engine {engine}"),
        (None, None) => String::new(),
    }
}

fn render_changelog(input: &ChangelogInput<'_>) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "## 版本概览\n");
    if input.app_changed {
        if input.target_app == &input.current.app {
            let _ = writeln!(out, "- **APP**: `v{}`", input.target_app);
        } else {
            let _ = writeln!(
                out,
                "- **APP**: `v{}` -> `v{}`",
                input.current.app, input.target_app
            );
        }
    } else {
        let _ = writeln!(out, "- **APP**: `v{}`（无变更）", input.target_app);
    }
    if input.engine_changed {
        if input.target_engine == &input.current.engine {
            let _ = writeln!(out, "- **ENGINE**: `v{}`", input.target_engine);
        } else {
            let _ = writeln!(
                out,
                "- **ENGINE**: `v{}` -> `v{}`",
                input.current.engine, input.target_engine
            );
        }
    } else {
        let _ = writeln!(out, "- **ENGINE**: `v{}`（无变更）", input.target_engine);
    }

    if input.app_changed {
        let _ = writeln!(out, "\n## APP 变更");
        if input.app_entries.is_empty() && input.app_auto_bumped_by_engine {
            let _ = writeln!(
                out,
                "\n- 联动引擎版本更新（`ENGINE v{}`），自动递增 APP patch 版本以产出新版安装包。",
                input.target_engine
            );
        } else if input.app_entries.is_empty() {
            let _ = writeln!(out, "\n- 手动指定版本发布。");
        } else {
            append_grouped_entries(&mut out, input.app_entries);
        }
    }

    if input.engine_changed {
        let _ = writeln!(out, "\n## ENGINE 变更");
        if input.engine_entries.is_empty() {
            let _ = writeln!(out, "\n- 手动指定版本发布。");
        } else {
            append_grouped_entries(&mut out, input.engine_entries);
        }
    }

    out.trim_end().to_owned()
}

fn append_grouped_entries(out: &mut String, entries: &[CommitEntry]) {
    let sections = [
        (CommitKind::Feat, "### Features"),
        (CommitKind::Fix, "### Fixes"),
        (CommitKind::Perf, "### Performance"),
        (CommitKind::Refactor, "### Refactoring"),
        (CommitKind::Revert, "### Reverts"),
    ];
    let mut rendered_any = false;
    for (kind, heading) in sections {
        let matching: Vec<&CommitEntry> =
            entries.iter().filter(|entry| entry.kind == kind).collect();
        if matching.is_empty() {
            continue;
        }
        rendered_any = true;
        let _ = writeln!(out, "\n{heading}\n");
        for entry in matching {
            append_entry_line(out, entry);
        }
    }
    let breaking_other: Vec<&CommitEntry> = entries
        .iter()
        .filter(|entry| entry.kind == CommitKind::Other && entry.breaking)
        .collect();
    if !breaking_other.is_empty() {
        rendered_any = true;
        let _ = writeln!(out, "\n### Breaking Changes\n");
        for entry in breaking_other {
            append_entry_line(out, entry);
        }
    }
    if !rendered_any {
        let _ = writeln!(out, "\n- 无记录的提交条目。");
    }
}

fn append_entry_line(out: &mut String, entry: &CommitEntry) {
    let breaking = if entry.breaking {
        "**[BREAKING]** "
    } else {
        ""
    };
    match &entry.scope {
        Some(scope) => {
            let _ = writeln!(
                out,
                "- {breaking}**{scope}**: {} ({})",
                entry.description, entry.short_hash
            );
        }
        None => {
            let _ = writeln!(
                out,
                "- {breaking}{} ({})",
                entry.description, entry.short_hash
            );
        }
    }
}

impl ReleasePlan {
    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "mode": self.mode.as_str(),
            "current": {
                "app": self.current_app.to_string(),
                "engine": self.current_engine.to_string(),
            },
            "tags": {
                "app_tagged": self.app_tagged,
                "engine_tagged": self.engine_tagged,
                "latest_app_tag": self.latest_app_tag,
                "latest_engine_tag": self.latest_engine_tag,
                "missing_tags": self.missing_tags,
                "publish_app_release": !self.app_tagged,
                "publish_engine_tag": !self.engine_tagged,
            },
            "next": {
                "app": self.next_app.to_string(),
                "engine": self.next_engine.to_string(),
                "app_bump": self.app_bump.map(BumpLevel::as_str),
                "engine_bump": self.engine_bump.map(BumpLevel::as_str),
                "app_auto_bumped_by_engine": self.app_auto_bumped_by_engine,
            },
            "pr_title": self.pr_title,
            "release_title": self.release_title,
            "changelog": self.changelog,
        })
    }

    fn render_text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "MODE {}", self.mode.as_str());
        let _ = writeln!(
            out,
            "CURRENT ENGINE {} (tag {}) | APP {} (tag {})",
            self.current_engine, self.latest_engine_tag, self.current_app, self.latest_app_tag
        );
        match self.mode {
            PlanMode::Release => {
                let _ = writeln!(out, "MISSING TAGS {}", self.missing_tags.join(", "));
            }
            PlanMode::PreparePr => {
                let _ = writeln!(
                    out,
                    "NEXT ENGINE {} ({}) | APP {} ({})",
                    self.next_engine,
                    self.engine_bump.map_or("unchanged", BumpLevel::as_str),
                    self.next_app,
                    self.app_bump.map_or("unchanged", BumpLevel::as_str),
                );
                let _ = writeln!(out, "PR TITLE {}", self.pr_title);
            }
            PlanMode::Noop => {
                let _ = writeln!(out, "NEXT unchanged");
            }
        }
        if !self.changelog.is_empty() {
            let _ = writeln!(out, "\n{}", self.changelog);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(version_plan);
}
