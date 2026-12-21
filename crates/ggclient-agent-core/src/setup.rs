//! First-run setup helpers: default game templates shown when the panel has
//! no assigned games, and the injectable executable-existence check used
//! before saving paths. The portable validation lives in `ggclient-ipc`.

use std::sync::Arc;

use ggclient_agent_storage::{EffectiveGameRecord, WorkspaceCacheRecord};
use ggclient_ipc::{SetupGame, SetupWorkspaceInfo};

/// Stable identifier prefix used for locally configured template games.
pub const DEFAULT_GAME_PREFIX: &str = "default-";

/// A default game card offered when the connected workspace has no panel games.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DefaultGameTemplate {
    pub game_id: &'static str,
    pub installation_id: &'static str,
    pub name: &'static str,
    pub artwork_url: Option<&'static str>,
    pub description: &'static str,
}

/// Default templates returned by `get_setup_games` when the panel game list is
/// empty. IDs are stable and local-only until staff add a path.
pub fn default_templates() -> Vec<DefaultGameTemplate> {
    vec![
        DefaultGameTemplate {
            game_id: "default-valorant",
            installation_id: "inst-default-valorant",
            name: "Valorant",
            artwork_url: Some(
                "https://media.valorant-api.com/maps/7eaecc1b-4337-bbf6-6ab9-04b8f06b3319/splash.png",
            ),
            description: "Tactical 5v5 character-based shooter. Attack or defend with precise gunplay and abilities.",
        },
        DefaultGameTemplate {
            game_id: "default-cs2",
            installation_id: "inst-default-cs2",
            name: "Counter-Strike 2",
            artwork_url: Some("https://cdn.cloudflare.steamstatic.com/steam/apps/730/library_hero.jpg"),
            description: "Tactical 5v5 shooter. Plant, defuse, and win the round with your squad.",
        },
        DefaultGameTemplate {
            game_id: "default-gtav",
            installation_id: "inst-default-gtav",
            name: "GTA V",
            artwork_url: Some("https://cdn.cloudflare.steamstatic.com/steam/apps/271590/library_hero.jpg"),
            description: "Open-world crime saga. Switch between Michael, Franklin and Trevor across Los Santos.",
        },
        DefaultGameTemplate {
            game_id: "default-fortnite",
            installation_id: "inst-default-fortnite",
            name: "Fortnite",
            artwork_url: None,
            description: "Drop in, build, and battle to be the last one standing in this battle royale.",
        },
        DefaultGameTemplate {
            game_id: "default-apex-legends",
            installation_id: "inst-default-apex-legends",
            name: "Apex Legends",
            artwork_url: Some("https://cdn.cloudflare.steamstatic.com/steam/apps/1172470/library_hero.jpg"),
            description: "Squad-based hero battle royale. Choose a Legend, drop in, and outlast the lobby.",
        },
        DefaultGameTemplate {
            game_id: "default-dota-2",
            installation_id: "inst-default-dota-2",
            name: "Dota 2",
            artwork_url: Some("https://cdn.cloudflare.steamstatic.com/steam/apps/570/library_hero.jpg"),
            description: "Two teams of five battle to destroy the enemy Ancient in this multiplayer strategy game.",
        },
    ]
}

/// Looks up a default template by its stable `game_id`.
pub fn default_template(game_id: &str) -> Option<DefaultGameTemplate> {
    default_templates()
        .into_iter()
        .find(|template| template.game_id == game_id)
}

/// Converts an effective game record into the kiosk-safe setup DTO. Strips
/// executable paths, working directories and launch arguments.
pub fn setup_game_from_effective(record: &EffectiveGameRecord) -> SetupGame {
    let path_added = record.path_added();
    SetupGame {
        game_id: record.game_id.clone(),
        installation_id: record.installation_id.clone(),
        name: record.name.clone(),
        artwork_url: record.artwork_url.clone(),
        description: record.description.clone(),
        enabled: record.enabled,
        path_added,
        path_source: if path_added {
            record.path_source.clone()
        } else {
            None
        },
    }
}

/// Converts a default template into a safe setup card, preserving any path
/// metadata already configured locally for the same ID.
pub fn setup_game_from_template(
    template: &DefaultGameTemplate,
    configured: Option<&EffectiveGameRecord>,
) -> SetupGame {
    let path_added = configured.is_some_and(EffectiveGameRecord::path_added);
    SetupGame {
        game_id: template.game_id.to_string(),
        installation_id: configured
            .map(|record| record.installation_id.clone())
            .filter(|id| !id.trim().is_empty())
            .unwrap_or_else(|| template.installation_id.to_string()),
        name: configured
            .map(|record| record.name.clone())
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| template.name.to_string()),
        artwork_url: configured
            .and_then(|record| record.artwork_url.clone())
            .or_else(|| template.artwork_url.map(ToString::to_string)),
        description: configured
            .and_then(|record| record.description.clone())
            .or_else(|| Some(template.description.to_string())),
        enabled: true,
        path_added,
        path_source: if path_added {
            configured.and_then(|record| record.path_source.clone())
        } else {
            None
        },
    }
}

/// Builds the cached workspace summary exposed by `get_setup_state`.
pub fn workspace_info_from_cache(cache: Option<&WorkspaceCacheRecord>) -> SetupWorkspaceInfo {
    match cache {
        Some(cache) => SetupWorkspaceInfo {
            slug: cache
                .tenant_slug
                .clone()
                .filter(|value| !value.trim().is_empty()),
            name: cache
                .tenant_name
                .clone()
                .filter(|value| !value.trim().is_empty()),
        },
        None => SetupWorkspaceInfo::default(),
    }
}

/// Injectable executable-existence check run before saving an exe path.
/// The real filesystem check only runs on Windows; on other platforms the
/// check is a no-op so portable tests can exercise the rest of the flow.
pub trait PathExistence: Send + Sync {
    fn exists(&self, exe_path: &str) -> bool;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemPathExistence;

impl PathExistence for SystemPathExistence {
    fn exists(&self, exe_path: &str) -> bool {
        #[cfg(windows)]
        {
            let trimmed = exe_path.trim();
            if trimmed.is_empty() {
                return false;
            }
            std::path::Path::new(trimmed).is_file()
        }
        #[cfg(not(windows))]
        {
            let _ = exe_path;
            true
        }
    }
}

/// Test double that treats every path as present or missing.
#[derive(Debug, Clone, Copy)]
pub struct FixedPathExistence {
    present: bool,
}

impl FixedPathExistence {
    pub fn all_present() -> Arc<dyn PathExistence> {
        Arc::new(Self { present: true })
    }

    pub fn none_present() -> Arc<dyn PathExistence> {
        Arc::new(Self { present: false })
    }
}

impl PathExistence for FixedPathExistence {
    fn exists(&self, _exe_path: &str) -> bool {
        self.present
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_templates_have_stable_ids_unique_names_and_artwork() {
        let templates = default_templates();
        let names: Vec<&str> = templates.iter().map(|t| t.name).collect();
        assert_eq!(
            names,
            vec![
                "Valorant",
                "Counter-Strike 2",
                "GTA V",
                "Fortnite",
                "Apex Legends",
                "Dota 2"
            ]
        );
        let ids: Vec<&str> = templates.iter().map(|t| t.game_id).collect();
        assert_eq!(
            ids,
            vec![
                "default-valorant",
                "default-cs2",
                "default-gtav",
                "default-fortnite",
                "default-apex-legends",
                "default-dota-2"
            ]
        );
        for template in &templates {
            assert!(template.game_id.starts_with(DEFAULT_GAME_PREFIX));
            assert!(template.installation_id.starts_with("inst-"));
            assert!(!template.description.is_empty());
            assert_eq!(default_template(template.game_id), Some(*template));
        }
        // Valorant uses the verified map splash; Fortnite has no stable direct
        // artwork URL so it falls back to the generated local cover.
        let by_id = |id: &str| templates.iter().find(|t| t.game_id == id).unwrap();
        assert_eq!(
            by_id("default-valorant").artwork_url,
            Some(
                "https://media.valorant-api.com/maps/7eaecc1b-4337-bbf6-6ab9-04b8f06b3319/splash.png"
            )
        );
        assert_eq!(by_id("default-fortnite").artwork_url, None);
        for (id, app_id) in [
            ("default-cs2", "730"),
            ("default-gtav", "271590"),
            ("default-apex-legends", "1172470"),
            ("default-dota-2", "570"),
        ] {
            assert_eq!(
                by_id(id).artwork_url.map(str::to_string),
                Some(format!(
                    "https://cdn.cloudflare.steamstatic.com/steam/apps/{app_id}/library_hero.jpg"
                ))
            );
        }
        assert!(default_template("nope").is_none());
    }

    #[test]
    fn template_setup_game_marks_configured_path_without_exposing_it() {
        let template = default_template("default-valorant").unwrap();
        let unconfigured = setup_game_from_template(&template, None);
        assert!(!unconfigured.path_added);
        assert_eq!(unconfigured.path_source, None);
        assert_eq!(unconfigured.installation_id, "inst-default-valorant");

        let record = EffectiveGameRecord {
            game_id: "default-valorant".into(),
            installation_id: "inst-local".into(),
            name: "Valorant".into(),
            artwork_url: None,
            description: None,
            enabled: true,
            exe_path: Some("C:\\Secret\\valorant.exe".into()),
            working_dir: Some("C:\\Secret".into()),
            launch_args: Some("--secret".into()),
            path_source: Some("local".into()),
            health_status: "unknown".into(),
        };
        let configured = setup_game_from_template(&template, Some(&record));
        assert!(configured.path_added);
        assert_eq!(configured.path_source.as_deref(), Some("local"));
        assert_eq!(configured.installation_id, "inst-local");
        let serialized = serde_json::to_string(&configured).unwrap();
        assert!(!serialized.contains("Secret"));
        assert!(!serialized.contains("valorant.exe"));
        assert!(!serialized.contains("--secret"));
    }

    #[test]
    fn workspace_info_from_cache_hides_blank_values() {
        let cache = WorkspaceCacheRecord {
            tenant_slug: Some("neon-arcade".into()),
            tenant_name: Some("Neon Arcade".into()),
            branch_name: None,
            pc_name: None,
            updated_at: "t".into(),
        };
        let info = workspace_info_from_cache(Some(&cache));
        assert_eq!(info.slug.as_deref(), Some("neon-arcade"));
        assert_eq!(info.name.as_deref(), Some("Neon Arcade"));
        let empty = SetupWorkspaceInfo {
            slug: None,
            name: None,
        };
        assert_eq!(workspace_info_from_cache(None), empty);
        let blank_cache = WorkspaceCacheRecord {
            tenant_slug: Some("  ".into()),
            tenant_name: Some("".into()),
            branch_name: None,
            pc_name: None,
            updated_at: "t".into(),
        };
        assert_eq!(
            workspace_info_from_cache(Some(&blank_cache)),
            SetupWorkspaceInfo::default()
        );
    }

    #[test]
    fn system_path_exists_is_injectable_on_all_platforms() {
        assert!(FixedPathExistence::all_present().exists("/anything"));
        assert!(!FixedPathExistence::none_present().exists("/anything"));
        // Default system checker is a no-op on non-Windows and never panics.
        let _ = SystemPathExistence.exists("");
        let _ = SystemPathExistence.exists("/tmp/does-not-exist");
    }
}
