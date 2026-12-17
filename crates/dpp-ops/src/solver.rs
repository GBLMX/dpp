use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use anyhow::{Context, Result, anyhow, bail};
use dpp_core::{
    DEFAULT_LOAD_WEIGHT, Dependency, DppError, LockFile, PackFormat, PackManifest, SourceConfig,
    SourceType, SourcesConfig, StaticIndex, StaticIndexPackage, WorldManifest,
};
use dpp_modrinth::{Hashes, ModrinthClient, ProjectVersion, VersionFile};
use pubgrub::{
    Dependencies, DependencyConstraints, DependencyProvider, PackageResolutionStatistics, Ranges,
    resolve,
};
use semver::{Version, VersionReq};

use crate::ensure_cached;
use crate::static_source::fetch_static_index;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct SolverError(String);

impl From<anyhow::Error> for SolverError {
    fn from(error: anyhow::Error) -> Self {
        Self(format!("{error:#}"))
    }
}

const ROOT_PACKAGE: &str = "__dpp_world__";

#[derive(Debug, Clone)]
pub struct SolvedPackage {
    pub source: String,
    pub source_name: String,
    pub load_weight: u16,
    pub conflicts: BTreeMap<String, String>,
    pub version: ProjectVersion,
    pub file: VersionFile,
    pub archive: PathBuf,
    pub manifest: Option<PackManifest>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct SolvePreferences {
    versions: BTreeMap<String, Version>,
    version_ids: BTreeMap<String, String>,
}

impl SolvePreferences {
    fn is_preferred(&self, package: &SolvedPackage) -> bool {
        self.version_ids
            .get(&package.source)
            .is_some_and(|version_id| version_id == &package.version.id)
            || self.versions.get(&package.source).is_some_and(|version| {
                Version::parse(&package.version.version_number)
                    .is_ok_and(|candidate| candidate == *version)
            })
    }
}

pub(crate) fn preferences_from_lock(lock: &LockFile) -> SolvePreferences {
    let mut preferences = SolvePreferences::default();
    for package in &lock.packages {
        if let Ok(version) = Version::parse(&package.version_number) {
            preferences.versions.insert(package.id.clone(), version);
        }
        if let Some(version_id) = &package.version_id {
            preferences
                .version_ids
                .insert(package.id.clone(), version_id.clone());
        }
    }
    preferences
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedRef {
    key: String,
    source_name: String,
    source_type: SourceType,
}

struct SourceRegistry {
    enabled: Vec<SourceConfig>,
    static_indexes: BTreeMap<String, StaticIndex>,
}

impl SourceRegistry {
    fn load(config: &SourcesConfig, client: &ModrinthClient) -> Result<Self> {
        let mut enabled = config
            .source
            .iter()
            .filter(|source| source.enabled)
            .cloned()
            .collect::<Vec<_>>();
        enabled.sort_by(|left, right| {
            left.priority
                .cmp(&right.priority)
                .then_with(|| left.name.cmp(&right.name))
        });
        if enabled.is_empty() {
            bail!("no enabled package sources; configure one with `dpp source add`");
        }
        let offline = client.is_offline();
        let mut static_indexes = BTreeMap::new();
        for source in &enabled {
            if source.kind == SourceType::Static {
                let index = fetch_static_index(source, offline)?;
                static_indexes.insert(source.name.clone(), index);
            }
        }
        Ok(Self {
            enabled,
            static_indexes,
        })
    }

    fn resolve_dependency(&self, key: &str, dependency: &Dependency) -> Result<ResolvedRef> {
        let mut source_selector = None;
        let mut locator = key.to_owned();
        if let Some((prefix, rest)) = key.split_once(':')
            && self.enabled.iter().any(|source| source.name == prefix)
        {
            source_selector = Some(prefix.to_owned());
            locator = rest.to_owned();
        }
        if let Dependency::Detailed(detail) = dependency {
            if let Some(project) = detail.project.as_deref().filter(|value| !value.is_empty()) {
                locator = project.to_owned();
            }
            if let Some(source) = detail.source.as_deref().filter(|value| !value.is_empty()) {
                source_selector = Some(source.to_owned());
            }
        }

        if let Some(selector) = source_selector {
            let source = self.source_by_selector(&selector)?;
            return Ok(ResolvedRef {
                key: locator,
                source_name: source.name.clone(),
                source_type: source.kind,
            });
        }

        let static_matches = self
            .enabled
            .iter()
            .filter(|source| {
                source.kind == SourceType::Static
                    && self.static_indexes.get(&source.name).is_some_and(|index| {
                        index
                            .packages
                            .iter()
                            .any(|package| package.id == locator && !package.yanked)
                    })
            })
            .collect::<Vec<_>>();
        match static_matches.as_slice() {
            [source] => {
                return Ok(ResolvedRef {
                    key: locator,
                    source_name: source.name.clone(),
                    source_type: source.kind,
                });
            }
            [_, _, ..] => {
                let names = static_matches
                    .iter()
                    .map(|source| source.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                bail!(
                    "package {locator:?} exists in multiple static sources ({names}); use source:id"
                );
            }
            [] => {}
        }

        if let Some(source) = self
            .enabled
            .iter()
            .find(|source| source.kind == SourceType::Modrinth)
        {
            return Ok(ResolvedRef {
                key: locator,
                source_name: source.name.clone(),
                source_type: source.kind,
            });
        }
        bail!("no enabled source provides package {locator:?}")
    }

    fn source_by_selector(&self, selector: &str) -> Result<&SourceConfig> {
        if let Some(source) = self.enabled.iter().find(|source| source.name == selector) {
            return Ok(source);
        }
        let matching = self
            .enabled
            .iter()
            .filter(|source| source.kind.as_str() == selector)
            .collect::<Vec<_>>();
        match matching.as_slice() {
            [source] => Ok(*source),
            [] => bail!("source {selector:?} is not configured"),
            _ => bail!(
                "source selector {selector:?} matches multiple configured sources; use the source name"
            ),
        }
    }
}

#[derive(Clone)]
struct Candidate {
    version: Version,
    project: ProjectVersion,
    file: VersionFile,
    source_name: String,
    static_package: Option<StaticIndexPackage>,
}

#[derive(Clone)]
struct ResolvedCandidate {
    archive: PathBuf,
    manifest: Option<PackManifest>,
}

struct Provider<'a> {
    client: &'a ModrinthClient,
    sources: &'a SourceRegistry,
    mc_version: &'a str,
    target: PackFormat,
    direct: &'a BTreeMap<String, Dependency>,
    preferred: &'a SolvePreferences,
    excluded: &'a BTreeSet<(String, String)>,
    candidates: RefCell<BTreeMap<(String, String), Vec<Candidate>>>,
    refs: RefCell<BTreeMap<String, ResolvedRef>>,
    resolved: RefCell<BTreeMap<(String, String, Version), ResolvedCandidate>>,
}

pub fn solve_world(
    manifest: &WorldManifest,
    mc_version: &str,
    target: PackFormat,
    client: &ModrinthClient,
) -> Result<Vec<SolvedPackage>> {
    let preferences = SolvePreferences::default();
    solve_world_with_preferences(manifest, mc_version, target, client, &preferences)
}

pub(crate) fn solve_world_with_preferences(
    manifest: &WorldManifest,
    mc_version: &str,
    target: PackFormat,
    client: &ModrinthClient,
    preferred: &SolvePreferences,
) -> Result<Vec<SolvedPackage>> {
    let config = SourcesConfig::load_default()?;
    solve_world_with_preferences_and_sources(
        manifest, mc_version, target, client, preferred, &config,
    )
}

pub(crate) fn solve_world_with_preferences_and_sources(
    manifest: &WorldManifest,
    mc_version: &str,
    target: PackFormat,
    client: &ModrinthClient,
    preferred: &SolvePreferences,
    config: &SourcesConfig,
) -> Result<Vec<SolvedPackage>> {
    let sources = SourceRegistry::load(config, client)?;
    let mut attempts = 0;
    solve_with_exclusions(
        manifest,
        mc_version,
        target,
        client,
        &sources,
        preferred,
        &BTreeSet::new(),
        &mut attempts,
    )
}

const MAX_CONFLICT_RETRIES: usize = 16;

#[allow(clippy::too_many_arguments)]
fn solve_with_exclusions(
    manifest: &WorldManifest,
    mc_version: &str,
    target: PackFormat,
    client: &ModrinthClient,
    sources: &SourceRegistry,
    preferred: &SolvePreferences,
    excluded: &BTreeSet<(String, String)>,
    attempts: &mut usize,
) -> Result<Vec<SolvedPackage>> {
    *attempts += 1;
    if *attempts > MAX_CONFLICT_RETRIES {
        bail!("conflict resolution exceeded {MAX_CONFLICT_RETRIES} attempts");
    }
    let selected = solve_once(
        manifest, mc_version, target, client, sources, preferred, excluded,
    )?;
    let Some((left, right)) = find_conflict(&selected) else {
        return Ok(selected);
    };

    let left_key = (left.source.clone(), left.version.id.clone());
    let right_key = (right.source.clone(), right.version.id.clone());
    let left_preferred = preferred.is_preferred(left);
    let right_preferred = preferred.is_preferred(right);
    let choices = if left_preferred && !right_preferred {
        [right_key, left_key]
    } else {
        [left_key, right_key]
    };

    let mut last_error = None;
    for key in choices {
        if excluded.contains(&key) {
            continue;
        }
        let mut next = excluded.clone();
        next.insert(key);
        match solve_with_exclusions(
            manifest, mc_version, target, client, sources, preferred, &next, attempts,
        ) {
            Ok(selected) => return Ok(selected),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| {
        anyhow!(
            "unresolved conflict between {} and {}; no alternative candidate",
            left.source,
            right.source
        )
    }))
}

fn solve_once(
    manifest: &WorldManifest,
    mc_version: &str,
    target: PackFormat,
    client: &ModrinthClient,
    sources: &SourceRegistry,
    preferred: &SolvePreferences,
    excluded: &BTreeSet<(String, String)>,
) -> Result<Vec<SolvedPackage>> {
    let provider = Provider {
        client,
        sources,
        mc_version,
        target,
        preferred,
        excluded,
        direct: &manifest.dependencies,
        candidates: RefCell::new(BTreeMap::new()),
        refs: RefCell::new(BTreeMap::new()),
        resolved: RefCell::new(BTreeMap::new()),
    };
    let root_version = Version::new(0, 0, 0);
    let solution = resolve(&provider, ROOT_PACKAGE.to_owned(), root_version)
        .map_err(|error| anyhow!("dependency resolution failed: {error:?}"))?;

    let mut selected = Vec::new();
    for (source, version) in solution.iter() {
        if source == ROOT_PACKAGE {
            continue;
        }
        let candidate = provider
            .find_candidate(source, version)?
            .with_context(|| format!("solver selected unavailable {source} {version}"))?;
        let resolved = provider.resolved_candidate(source, &candidate)?;
        let mut conflicts = candidate
            .static_package
            .as_ref()
            .map(|package| package.conflicts.clone())
            .unwrap_or_default();
        if let Some(manifest) = &resolved.manifest {
            conflicts.extend(manifest.conflicts.clone());
        }
        let load_weight = candidate
            .static_package
            .as_ref()
            .map(|package| package.load_weight)
            .unwrap_or(DEFAULT_LOAD_WEIGHT);
        selected.push(SolvedPackage {
            source: source.clone(),
            source_name: candidate.source_name.clone(),
            load_weight,
            conflicts,
            version: candidate.project,
            file: candidate.file,
            archive: resolved.archive,
            manifest: resolved.manifest,
        });
    }
    selected.sort_by(|left, right| left.source.cmp(&right.source));
    Ok(selected)
}

fn find_conflict(selected: &[SolvedPackage]) -> Option<(&SolvedPackage, &SolvedPackage)> {
    let mut aliases = BTreeMap::new();
    for package in selected {
        aliases.insert(package.source.as_str(), package);
        aliases.insert(package.version.project_id.as_str(), package);
        if let Some(manifest) = &package.manifest {
            aliases.insert(manifest.package.id.as_str(), package);
        }
    }

    for package in selected {
        let mut targets = BTreeSet::new();
        targets.extend(package.conflicts.keys().map(String::as_str));
        if let Some(manifest) = &package.manifest {
            targets.extend(manifest.conflicts.keys().map(String::as_str));
        }
        for dependency in &package.version.dependencies {
            if dependency.dependency_type == "incompatible"
                && let Some(project_id) = dependency.project_id.as_deref()
            {
                targets.insert(project_id);
            }
        }
        for target in targets {
            if let Some(other) = aliases.get(target)
                && other.source != package.source
            {
                return Some((package, other));
            }
        }
    }
    None
}

impl<'a> Provider<'a> {
    fn remember_ref(&self, resolved: &ResolvedRef) -> Result<()> {
        let mut refs = self.refs.borrow_mut();
        if let Some(existing) = refs.get(&resolved.key)
            && existing.source_name != resolved.source_name
        {
            bail!(
                "package {} resolved from both {} and {}",
                resolved.key,
                existing.source_name,
                resolved.source_name
            );
        }
        refs.insert(resolved.key.clone(), resolved.clone());
        Ok(())
    }

    fn resolve_key(&self, key: &str, dependency: &Dependency) -> Result<ResolvedRef> {
        let resolved = self.sources.resolve_dependency(key, dependency)?;
        self.remember_ref(&resolved)?;
        Ok(resolved)
    }

    fn ref_for_package(&self, package: &str) -> Result<ResolvedRef> {
        if let Some(resolved) = self.refs.borrow().get(package) {
            return Ok(resolved.clone());
        }
        let resolved = self
            .sources
            .resolve_dependency(package, &Dependency::Version("*".to_owned()))?;
        self.remember_ref(&resolved)?;
        Ok(resolved)
    }

    fn load_candidates(&self, resolved: &ResolvedRef) -> Result<Vec<Candidate>> {
        let cache_key = (resolved.source_name.clone(), resolved.key.clone());
        if let Some(candidates) = self.candidates.borrow().get(&cache_key) {
            return Ok(candidates.clone());
        }

        let candidates = match resolved.source_type {
            SourceType::Modrinth => self.load_modrinth_candidates(resolved)?,
            SourceType::Static => self.load_static_candidates(resolved)?,
        };
        self.candidates
            .borrow_mut()
            .insert(cache_key, candidates.clone());
        Ok(candidates)
    }

    fn load_modrinth_candidates(&self, resolved: &ResolvedRef) -> Result<Vec<Candidate>> {
        let versions = self
            .client
            .project_versions(&resolved.key, Some(self.mc_version))
            .with_context(|| {
                format!(
                    "failed to list Modrinth versions for {} (source {})",
                    resolved.key, resolved.source_name
                )
            })?;
        let mut unique = BTreeMap::new();
        let mut legacy = Vec::new();
        for project in versions {
            if !project.is_datapack() || !project.supports_game_version(self.mc_version) {
                continue;
            }
            let Some(file) = project.datapack_file().cloned() else {
                continue;
            };
            let candidate = |version| Candidate {
                version,
                project: project.clone(),
                file: file.clone(),
                source_name: resolved.source_name.clone(),
                static_package: None,
            };
            match Version::parse(&project.version_number) {
                Ok(version) => {
                    unique.entry(version.clone()).or_insert(candidate(version));
                }
                Err(_) => {
                    let version = Version::parse(&format!("0.0.0+legacy.{}", legacy.len()))
                        .expect("synthetic legacy version");
                    legacy.push(candidate(version));
                }
            }
        }
        Ok(sort_candidates(unique, legacy))
    }

    fn load_static_candidates(&self, resolved: &ResolvedRef) -> Result<Vec<Candidate>> {
        let index = self
            .sources
            .static_indexes
            .get(&resolved.source_name)
            .with_context(|| {
                format!(
                    "static source {} index is unavailable",
                    resolved.source_name
                )
            })?;
        let mut unique = BTreeMap::new();
        let mut legacy = Vec::new();
        for package in index.versions(&resolved.key) {
            if package.yanked || !package.supports_format(self.target) {
                continue;
            }
            let file = static_version_file(package);
            let project = static_project_version(package, self.mc_version, &file);
            let candidate = |version| Candidate {
                version,
                project: project.clone(),
                file: file.clone(),
                source_name: resolved.source_name.clone(),
                static_package: Some(package.clone()),
            };
            match Version::parse(&package.version) {
                Ok(version) => {
                    unique.entry(version.clone()).or_insert(candidate(version));
                }
                Err(_) => {
                    let version = Version::parse(&format!("0.0.0+legacy.{}", legacy.len()))
                        .expect("synthetic legacy version");
                    legacy.push(candidate(version));
                }
            }
        }
        Ok(sort_candidates(unique, legacy))
    }

    fn version_set_for_ref(
        &self,
        resolved: &ResolvedRef,
        requirement: &str,
    ) -> Result<Ranges<Version>> {
        let requirement = VersionReq::parse(requirement).with_context(|| {
            format!(
                "invalid version requirement {requirement:?} for {}",
                resolved.key
            )
        })?;
        let mut set = Ranges::empty();
        for candidate in self.load_candidates(resolved)? {
            if requirement.matches(&candidate.version) {
                set = set.union(&Ranges::singleton(candidate.version));
            }
        }
        Ok(set)
    }

    fn dependency_constraint(
        &self,
        key: &str,
        dependency: &Dependency,
    ) -> Result<(String, Ranges<Version>)> {
        let resolved = self.resolve_key(key, dependency)?;
        let set = self.version_set_for_ref(&resolved, dependency_version(dependency))?;
        Ok((resolved.key, set))
    }

    fn find_candidate(&self, package: &str, version: &Version) -> Result<Option<Candidate>> {
        let resolved = self.ref_for_package(package)?;
        Ok(self
            .load_candidates(&resolved)?
            .into_iter()
            .find(|candidate| &candidate.version == version))
    }

    fn compatible_candidate(
        &self,
        package: &str,
        candidate: &Candidate,
    ) -> Result<Option<ResolvedCandidate>> {
        let key = (
            candidate.source_name.clone(),
            package.to_owned(),
            candidate.version.clone(),
        );
        if let Some(resolved) = self.resolved.borrow().get(&key) {
            return Ok(Some(resolved.clone()));
        }

        let archive = ensure_cached(self.client, &candidate.file)?;
        match dpp_core::inspect_zip(&archive, self.target) {
            Ok(_) => {}
            Err(DppError::PackIncompatible { .. }) => return Ok(None),
            Err(error) => return Err(error.into()),
        }
        let manifest = PackManifest::load_from_zip(&archive)?;
        let resolved = ResolvedCandidate { archive, manifest };
        self.resolved.borrow_mut().insert(key, resolved.clone());
        Ok(Some(resolved))
    }

    fn resolved_candidate(
        &self,
        package: &str,
        candidate: &Candidate,
    ) -> Result<ResolvedCandidate> {
        self.compatible_candidate(package, candidate)?
            .with_context(|| {
                format!(
                    "{} {} does not support data pack format {}",
                    package, candidate.version, self.target
                )
            })
    }

    fn root_dependencies(&self) -> Result<DependencyConstraints<String, Ranges<Version>>> {
        let mut constraints = Vec::new();
        for (key, dependency) in self.direct {
            constraints.push(self.dependency_constraint(key, dependency)?);
        }
        Ok(constraints.into_iter().collect())
    }

    fn candidate_dependencies(
        &self,
        candidate: &Candidate,
        resolved: &ResolvedCandidate,
    ) -> Result<DependencyConstraints<String, Ranges<Version>>> {
        let mut constraints = Vec::new();
        if let Some(manifest) = &resolved.manifest {
            for (key, dependency) in &manifest.dependencies {
                constraints.push(self.dependency_constraint(key, dependency)?);
            }
            return Ok(constraints.into_iter().collect());
        }
        if let Some(static_package) = &candidate.static_package {
            for (key, dependency) in &static_package.dependencies {
                constraints.push(self.dependency_constraint(key, dependency)?);
            }
            return Ok(constraints.into_iter().collect());
        }

        // Legacy Modrinth packs have no in-pack dependency ranges. Use
        // Modrinth's required project dependencies as a conservative fallback.
        for dependency in &candidate.project.dependencies {
            if dependency.dependency_type != "required" {
                continue;
            }
            let Some(project_id) = dependency.project_id.as_deref() else {
                continue;
            };
            let wildcard = Dependency::Version("*".to_owned());
            constraints.push(self.dependency_constraint(project_id, &wildcard)?);
        }
        Ok(constraints.into_iter().collect())
    }
}

fn sort_candidates(
    unique: BTreeMap<Version, Candidate>,
    mut legacy: Vec<Candidate>,
) -> Vec<Candidate> {
    if unique.is_empty() {
        legacy.sort_by(|left, right| {
            right
                .project
                .date_published
                .cmp(&left.project.date_published)
        });
        legacy
    } else {
        unique.into_values().rev().collect()
    }
}

fn static_version_file(package: &StaticIndexPackage) -> VersionFile {
    VersionFile {
        filename: static_file_name(&package.url),
        hashes: Hashes {
            sha512: package.sha512.clone(),
            sha1: None,
        },
        url: package.url.clone(),
        primary: true,
        size: package.size,
        file_type: Some("zip".to_owned()),
    }
}

fn static_project_version(
    package: &StaticIndexPackage,
    mc_version: &str,
    file: &VersionFile,
) -> ProjectVersion {
    ProjectVersion {
        id: format!("{}:{}", package.id, package.version),
        project_id: package.id.clone(),
        name: package.id.clone(),
        version_number: package.version.clone(),
        dependencies: Vec::new(),
        game_versions: vec![mc_version.to_owned()],
        loaders: vec!["datapack".to_owned()],
        version_type: "release".to_owned(),
        status: Some("listed".to_owned()),
        date_published: package.published_at.clone(),
        downloads: 0,
        files: vec![file.clone()],
    }
}

fn static_file_name(url: &str) -> String {
    let without_query = url.split(['?', '#']).next().unwrap_or(url);
    let name = without_query.rsplit('/').next().unwrap_or("pack.zip");
    if name.is_empty() {
        "pack.zip".to_owned()
    } else {
        name.to_owned()
    }
}

impl DependencyProvider for Provider<'_> {
    type P = String;
    type V = Version;
    type VS = Ranges<Version>;
    type M = String;
    type Err = SolverError;
    type Priority = usize;

    fn prioritize(
        &self,
        _package: &Self::P,
        _range: &Self::VS,
        _statistics: &PackageResolutionStatistics,
    ) -> Self::Priority {
        0
    }

    fn choose_version(
        &self,
        package: &Self::P,
        range: &Self::VS,
    ) -> Result<Option<Self::V>, Self::Err> {
        if package == ROOT_PACKAGE {
            let root = Version::new(0, 0, 0);
            return Ok(range.contains(&root).then_some(root));
        }

        let resolved = self.ref_for_package(package)?;
        let candidates = self.load_candidates(&resolved)?;
        if let Some(preferred) = self.preferred.versions.get(package)
            && let Some(candidate) = candidates.iter().find(|candidate| {
                &candidate.version == preferred
                    && range.contains(&candidate.version)
                    && !self
                        .excluded
                        .contains(&(package.clone(), candidate.project.id.clone()))
            })
            && self.compatible_candidate(package, candidate)?.is_some()
        {
            return Ok(Some(candidate.version.clone()));
        }
        if let Some(preferred) = self.preferred.version_ids.get(package)
            && let Some(candidate) = candidates.iter().find(|candidate| {
                candidate.project.id == *preferred
                    && range.contains(&candidate.version)
                    && !self
                        .excluded
                        .contains(&(package.clone(), candidate.project.id.clone()))
            })
            && self.compatible_candidate(package, candidate)?.is_some()
        {
            return Ok(Some(candidate.version.clone()));
        }
        for candidate in candidates {
            if !range.contains(&candidate.version)
                || self
                    .excluded
                    .contains(&(package.clone(), candidate.project.id.clone()))
            {
                continue;
            }
            if self.compatible_candidate(package, &candidate)?.is_some() {
                return Ok(Some(candidate.version));
            }
        }
        Ok(None)
    }

    fn get_dependencies(
        &self,
        package: &Self::P,
        version: &Self::V,
    ) -> Result<Dependencies<Self::P, Self::VS, Self::M>, Self::Err> {
        if package == ROOT_PACKAGE {
            return Ok(Dependencies::Available(self.root_dependencies()?));
        }

        let candidate = self
            .find_candidate(package, version)?
            .with_context(|| format!("candidate {package} {version} disappeared"))?;
        let resolved = self.resolved_candidate(package, &candidate)?;
        let dependencies = self.candidate_dependencies(&candidate, &resolved)?;
        Ok(Dependencies::Available(dependencies))
    }
}

fn dependency_version(dependency: &Dependency) -> &str {
    match dependency {
        Dependency::Version(version) => version,
        Dependency::Detailed(detail) => &detail.version,
    }
}
