//! The settings file round trip: what the person changes over the control channel is what the
//! next start reads.

use craft_settings::Location;
use hallway_automation::{Host, dispatch, keys};
use hallway_settings::Settings;
use serde_json::json;

fn folder(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("st-settings-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[test]
fn a_shortcut_set_in_one_run_is_there_in_the_next() {
    let dir = folder("roundtrip");
    let (mut settings, problems) = Settings::open_in(Location::Dir(dir.clone()));
    assert!(problems.is_empty(), "{problems:?}");
    let mut host = Host::fixture("new-user").unwrap();
    settings.apply(&mut host);
    dispatch(&mut host, "keys.set", &json!({"command": "nav.quickSwitch", "keys": ["Ctrl+P"]})).unwrap();
    settings.tick(&mut host);
    settings.flush().unwrap();

    let (settings, _) = Settings::open_in(Location::Dir(dir.clone()));
    let mut next = Host::fixture("new-user").unwrap();
    settings.apply(&mut next);
    assert_eq!(keys::keys_for(&next.keymap, "nav.quickSwitch"), vec!["Ctrl+P".to_string()]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn time_choices_made_by_command_are_kept_and_a_bad_zone_falls_back() {
    let dir = folder("time");
    let (mut settings, _) = Settings::open_in(Location::Dir(dir.clone()));
    let mut host = Host::fixture("new-user").unwrap();
    settings.apply(&mut host);
    host.execute("time.set", &json!({"zone": "Asia/Kolkata", "hours": "12h"})).unwrap();
    settings.tick(&mut host);
    let text = std::fs::read_to_string(dir.join("config.toml")).unwrap();
    assert!(text.contains("Asia/Kolkata") && text.contains("12h"), "{text}");

    let (settings, _) = Settings::open_in(Location::Dir(dir.clone()));
    let mut next = Host::fixture("new-user").unwrap();
    settings.apply(&mut next);
    assert_eq!(next.session.view().time.zone, "Asia/Kolkata");

    std::fs::write(dir.join("config.toml"), "schema_version = 1\n[time]\nzone = \"Mars/Olympus\"\n").unwrap();
    let (settings, _) = Settings::open_in(Location::Dir(dir.clone()));
    let mut odd = Host::fixture("new-user").unwrap();
    settings.apply(&mut odd);
    let view = odd.session.view();
    assert_ne!(view.time.zone, "Mars/Olympus");
    assert!(view.notice.is_some_and(|n| n.contains("Mars/Olympus")), "the person is told");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_saved_copy_reopens_the_account_and_signing_out_deletes_it() {
    let dir = folder("copy");
    let (mut settings, _) = Settings::open_in(Location::Dir(dir.join("config")));
    settings.keep_saved_in(Some(dir.join("cache")));
    let mut host = Host::fixture("busy-org").unwrap();
    host.execute("nav.select", &json!({"conversation": "t1c0"})).unwrap();
    settings.save_copy(&mut host, true);
    let file =
        std::fs::read_dir(dir.join("cache")).unwrap().flatten().find(|e| e.file_name().to_string_lossy().starts_with("account-")).unwrap().path();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o077, 0, "only you can read it");
    }

    let scenario = hallway_fixtures::Scenario::load("busy-org").unwrap();
    let session = hallway_engine::Session::new(hallway_model::FixedClock(scenario.now));
    let mut next = Host::new(session, Box::new(hallway_fixtures::FixtureProvider::new(scenario)), "busy-org");
    assert!(settings.restore_saved(&mut next));
    assert!(next.session.view().saved.is_some());

    assert_eq!(hallway_settings::saved::forget(&dir.join("cache")).unwrap(), 1);
    let mut after = Host::new(
        hallway_engine::Session::new(hallway_model::FixedClock(chrono::Utc::now())),
        Box::new(hallway_fixtures::FixtureProvider::new(hallway_fixtures::Scenario::load("busy-org").unwrap())),
        "busy-org",
    );
    assert!(!settings.restore_saved(&mut after), "nothing left after signing out");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pictures_in_kept_messages_show_at_once_next_time_and_go_with_the_copy() {
    let dir = folder("pictures");
    let (mut settings, _) = Settings::open_in(Location::Dir(dir.join("config")));
    settings.keep_saved_in(Some(dir.join("cache")));
    let scenario = hallway_fixtures::Scenario::load("busy-org").unwrap();
    let with = scenario.messages.iter().find(|m| !m.images.is_empty()).unwrap().clone();
    let mut host = Host::fixture("busy-org").unwrap();
    host.execute("nav.select", &json!({"conversation": with.conversation})).unwrap();
    host.settle();
    assert!(host.session.image(with.images[0].id.as_str()).is_some(), "it came");
    settings.save_copy(&mut host, true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.join("cache").join("pictures")).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "only you can read them");
    }

    // The next start, before the provider has answered anything.
    let session = hallway_engine::Session::new(hallway_model::FixedClock(scenario.now));
    let mut next = Host::new(session, Box::new(hallway_fixtures::FixtureProvider::new(scenario)), "busy-org");
    assert!(settings.restore_saved(&mut next));
    assert!(next.session.image(with.images[0].id.as_str()).is_some(), "the picture shows from what was kept");

    hallway_settings::saved::forget(&dir.join("cache")).unwrap();
    assert!(!dir.join("cache").join("pictures").exists(), "signing out takes them too");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_damaged_file_is_kept_aside_and_the_app_still_starts() {
    let dir = folder("damaged");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.toml"), "shortcuts = [[[ not toml").unwrap();
    let (settings, problems) = Settings::open_in(Location::Dir(dir.clone()));
    assert!(problems.iter().any(|p| p.contains("damaged")), "the person is told: {problems:?}");
    let mut host = Host::fixture("new-user").unwrap();
    settings.apply(&mut host);
    assert_eq!(keys::keys_for(&host.keymap, "nav.quickSwitch"), vec!["Ctrl+K".to_string()], "defaults");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn channel_slug_names_defaults_on_and_roundtrips_through_config_toml() {
    let dir = folder("channel-slugs");
    let (mut settings, _) = Settings::open_in(Location::Dir(dir.clone()));
    let mut host = Host::fixture("busy-org").unwrap();
    settings.apply(&mut host);
    assert!(host.session.channel_slugs(), "enabled by default");

    host.execute("channels.slugNames", &json!({"on": false})).unwrap();
    settings.tick(&mut host);
    let text = std::fs::read_to_string(dir.join("config.toml")).unwrap();
    assert!(text.contains("[channels]") && text.contains("slug_names = false"), "{text}");

    let (settings, _) = Settings::open_in(Location::Dir(dir.clone()));
    let mut next = Host::fixture("busy-org").unwrap();
    settings.apply(&mut next);
    assert!(!next.session.channel_slugs(), "opt-out persists to the next run");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn multi_account_profiles_persist_and_isolate_saved_copies() {
    let dir = folder("multi-account");
    let (mut settings, _) = Settings::open_in(Location::Dir(dir.join("config")));
    let initial = settings.accounts();
    assert_eq!(initial.active, "default");
    assert_eq!(initial.profiles.len(), 1);

    let custom_id = "11111111-2222-3333-4444-555555555555";
    settings
        .update_accounts(|a| {
            let id = a.next_id("Client Org");
            assert_eq!(id, "client-org");
            a.profiles.push(hallway_settings::AccountProfile {
                id: id.clone(),
                label: "Client Org".into(),
                client_id: Some(custom_id.into()),
                tenant: Some("contoso.onmicrosoft.com".into()),
                channel_edits: true,
                user_name: None,
                user_id: None,
            });
            a.active = id;
        })
        .unwrap();

    // Reload from disk and verify custom registration & active profile persisted.
    let (reloaded, _) = Settings::open_in(Location::Dir(dir.join("config")));
    let accounts = reloaded.accounts();
    assert_eq!(accounts.active, "client-org");
    let active = accounts.active_profile().unwrap();
    assert_eq!(active.client_id.as_deref(), Some(custom_id));
    assert_eq!(active.tenant.as_deref(), Some("contoso.onmicrosoft.com"));
    assert!(active.channel_edits);

    // Offline cache isolation: a non-default profile with no saved user_id must not restore another account's copy.
    let cache = dir.join("cache");
    let mut s = reloaded;
    s.keep_saved_in(Some(cache.clone()));
    let mut host = Host::fixture("busy-org").unwrap();
    s.save_copy(&mut host, true);

    let mut fresh_other = Host::new(
        hallway_engine::Session::new(hallway_model::FixedClock(chrono::Utc::now())),
        Box::new(hallway_fixtures::FixtureProvider::new(hallway_fixtures::Scenario::load("busy-org").unwrap())),
        "busy-org",
    );
    assert!(!s.restore_saved_for(&mut fresh_other, None, false), "new profile never flashes another account's copy");
    assert!(s.restore_saved_for(&mut fresh_other, Some("me"), false), "matching user_id restores its own copy");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn colour_theme_persists_across_restarts_and_can_return_to_auto() {
    let dir = folder("theme-roundtrip");
    let (mut settings, problems) = Settings::open_in(Location::Dir(dir.clone()));
    assert!(problems.is_empty(), "{problems:?}");
    let mut host = Host::fixture("busy-org").unwrap();
    settings.apply(&mut host);

    // Existing [accounts] written first (as happens on sign-in) must not block saving a theme.
    settings
        .update_accounts(|a| {
            a.profiles[0].user_id = Some("uid-1".into());
            a.profiles[0].user_name = Some("Ada".into());
        })
        .unwrap();

    host.execute("appearance.set", &json!({"theme": "nord"})).unwrap();
    settings.tick(&mut host);
    let text = std::fs::read_to_string(dir.join("config.toml")).unwrap();
    assert!(text.contains("theme = \"nord\""), "{text}");

    let (mut reopened, problems) = Settings::open_in(Location::Dir(dir.clone()));
    assert!(problems.is_empty(), "{problems:?}");
    let mut next = Host::fixture("busy-org").unwrap();
    reopened.apply(&mut next);
    assert_eq!(next.session.appearance().theme.as_deref(), Some("nord"), "saved theme sticks across restarts");

    // Returning to Auto must overwrite the saved theme in config.toml rather than leaving the old one behind.
    next.execute("appearance.set", &json!({"theme": "auto"})).unwrap();
    reopened.tick(&mut next);
    let (after_auto, problems) = Settings::open_in(Location::Dir(dir.clone()));
    assert!(problems.is_empty(), "{problems:?}");
    assert!(after_auto.prefs().appearance.theme.is_none(), "switching back to auto persists: {:?}", after_auto.prefs().appearance.theme);

    // An older config.toml with an empty [appearance] table still loads cleanly as auto.
    std::fs::write(dir.join("config.toml"), "schema_version = 1\n\n[appearance]\n").unwrap();
    let (legacy, problems) = Settings::open_in(Location::Dir(dir.clone()));
    assert!(problems.is_empty(), "{problems:?}");
    assert!(legacy.prefs().appearance.theme.is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stale_write_probe_does_not_leave_settings_read_only() {
    let dir = folder("stale-probe");
    std::fs::create_dir_all(&dir).unwrap();
    // Simulate a leftover write-probe file from a transient Windows lock during check_writable cleanup.
    let probe = dir.join(format!(".craft-settings-probe-{}", std::process::id()));
    std::fs::write(&probe, b"").unwrap();

    let (mut settings, problems) = Settings::open_in(Location::Dir(dir.clone()));
    assert!(problems.is_empty(), "stale probe should be recovered: {problems:?}");

    let mut host = Host::fixture("busy-org").unwrap();
    settings.apply(&mut host);
    host.execute("appearance.set", &json!({"theme": "catppuccin-mocha"})).unwrap();
    settings.tick(&mut host);

    let (reopened, _) = Settings::open_in(Location::Dir(dir.clone()));
    assert_eq!(reopened.prefs().appearance.theme.as_deref(), Some("catppuccin-mocha"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn failed_save_is_retried_and_persisted_once_config_is_writable_again() {
    let dir = folder("retry-save");
    let (mut settings, problems) = Settings::open_in(Location::Dir(dir.clone()));
    assert!(problems.is_empty(), "{problems:?}");
    let mut host = Host::fixture("busy-org").unwrap();
    settings.apply(&mut host);

    // Block config.toml with a directory so the initial flush fails (simulating a transient lock).
    let config_path = dir.join("config.toml");
    std::fs::create_dir_all(&config_path).unwrap();
    host.execute("appearance.set", &json!({"theme": "dracula"})).unwrap();
    settings.tick(&mut host);
    assert!(host.session.view().notice.as_deref().is_some_and(|n| n.contains("Settings weren't saved")), "failure is surfaced");

    // Clear the blocker and wait past craft-settings's 500ms debounce so tick() drives the retry.
    std::fs::remove_dir(&config_path).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(550));
    settings.tick(&mut host);

    let (reopened, _) = Settings::open_in(Location::Dir(dir.clone()));
    assert_eq!(reopened.prefs().appearance.theme.as_deref(), Some("dracula"), "pending theme lands on disk once retry succeeds");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn relay_defaults_to_hosted_url_and_disable_or_override_persists_across_restarts() {
    let dir = folder("relay-default");
    let (mut settings, problems) = Settings::open_in(Location::Dir(dir.clone()));
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(settings.prefs().relay.effective_url(), Some(hallway_settings::DEFAULT_RELAY_URL));

    // Explicitly disabling writes `url = ""` so restarts do not re-enable the default relay.
    settings.set_relay_url(None).unwrap();
    let (reopened_off, _) = Settings::open_in(Location::Dir(dir.clone()));
    assert_eq!(reopened_off.prefs().relay.effective_url(), None);

    // Setting a custom self-hosted URL overrides the default across restarts.
    let mut settings = reopened_off;
    settings.set_relay_url(Some("https://relay.example.com".into())).unwrap();
    let (reopened_custom, _) = Settings::open_in(Location::Dir(dir.clone()));
    assert_eq!(reopened_custom.prefs().relay.effective_url(), Some("https://relay.example.com"));
    let _ = std::fs::remove_dir_all(&dir);
}
