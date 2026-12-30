//! The `panel` block of settings.json: defaults, every key, invalid values naming their key, unknown keys ignored, and
//! the viewer cap taken from it.

use serde_json::{Value, json};
use spidair_tui::panel::image::ImageMode;
use spidair_tui::panel::settings::{InvalidSetting, PanelSettings};
use spidair_tui::panel::viewer::ViewerConfig;

fn read(v: &Value) -> Result<PanelSettings, InvalidSetting> {
    PanelSettings::from_json(v)
}

fn key_of(v: &Value) -> &'static str {
    match read(v) {
        Err(e) => e.key,
        Ok(s) => panic!("should be rejected: {s:?}"),
    }
}

#[test]
fn defaults_are_60_auto_and_open() {
    let d = PanelSettings::default();
    assert_eq!(d.max_width_pct, 60);
    assert_eq!(d.images, ImageMode::Auto);
    assert!(d.auto_open_browser);
    assert_eq!(d.width_pct, 28);
    assert!(!d.low_motion);
}

#[test]
fn missing_block_or_non_object_gives_defaults() {
    let defaults = PanelSettings::default();
    assert_eq!(read(&json!({})).unwrap(), defaults);
    assert_eq!(read(&json!({ "panel": null })).unwrap(), defaults);
    assert_eq!(read(&json!({ "panel": "wide" })).unwrap(), defaults);
    assert_eq!(read(&json!({ "panel": {} })).unwrap(), defaults);
}

#[test]
fn every_key_is_read() {
    let s = read(&json!({
        "panel": { "maxWidthPct": 35, "images": "off", "autoOpenBrowser": false }
    }))
    .unwrap();
    assert_eq!(s.max_width_pct, 35);
    assert_eq!(s.images, ImageMode::Off);
    assert!(!s.auto_open_browser);

    let on = read(&json!({ "panel": { "images": "on" } })).unwrap();
    assert_eq!(on.images, ImageMode::On);
    assert_eq!(on.max_width_pct, 60, "absent keys keep their default");
    assert!(on.auto_open_browser);
}

#[test]
fn width_bounds_are_1_and_100() {
    assert_eq!(
        read(&json!({ "panel": { "maxWidthPct": 1 } })).unwrap().max_width_pct,
        1
    );
    assert_eq!(
        read(&json!({ "panel": { "maxWidthPct": 100 } })).unwrap().max_width_pct,
        100
    );
    assert_eq!(key_of(&json!({ "panel": { "maxWidthPct": 0 } })), "panel.maxWidthPct");
    assert_eq!(key_of(&json!({ "panel": { "maxWidthPct": 101 } })), "panel.maxWidthPct");
    assert_eq!(
        key_of(&json!({ "panel": { "maxWidthPct": 70_000 } })),
        "panel.maxWidthPct"
    );
}

#[test]
fn invalid_values_name_their_key() {
    assert_eq!(
        key_of(&json!({ "panel": { "maxWidthPct": "60" } })),
        "panel.maxWidthPct"
    );
    assert_eq!(
        key_of(&json!({ "panel": { "maxWidthPct": 60.5 } })),
        "panel.maxWidthPct"
    );
    assert_eq!(key_of(&json!({ "panel": { "images": "yes" } })), "panel.images");
    assert_eq!(key_of(&json!({ "panel": { "images": true } })), "panel.images");
    assert_eq!(
        key_of(&json!({ "panel": { "autoOpenBrowser": "no" } })),
        "panel.autoOpenBrowser"
    );
    assert_eq!(
        key_of(&json!({ "panel": { "autoOpenBrowser": 1 } })),
        "panel.autoOpenBrowser"
    );

    let msg = read(&json!({ "panel": { "images": "yes" } })).unwrap_err().to_string();
    assert!(msg.contains("panel.images") && msg.contains("yes"), "{msg}");
}

#[test]
fn unknown_keys_are_ignored() {
    let s = read(&json!({
        "defaultModel": "m",
        "panel": { "maxWidthPct": 50, "colour": "red", "zoom": 3 }
    }))
    .unwrap();
    assert_eq!(s.max_width_pct, 50);
    assert_eq!(s.images, ImageMode::Auto);
}

#[test]
fn constructor_validates_the_width() {
    let ok = PanelSettings::new(100, ImageMode::On, false).unwrap();
    assert_eq!(
        (ok.max_width_pct, ok.images, ok.auto_open_browser),
        (100, ImageMode::On, false)
    );
    assert_eq!(
        PanelSettings::new(0, ImageMode::Auto, true).unwrap_err().key,
        "panel.maxWidthPct"
    );
}

#[test]
fn viewer_cap_comes_from_the_settings() {
    let s = read(&json!({ "panel": { "maxWidthPct": 35 } })).unwrap();
    assert_eq!(ViewerConfig::from(&s).max_width_pct(), 35);
    assert_eq!(ViewerConfig::from(&PanelSettings::default()), ViewerConfig::default());
}

#[test]
fn width_pct_and_low_motion_have_defaults() {
    let s = read(&json!({ "panel": { "widthPct": 40, "lowMotion": true } })).unwrap();
    assert_eq!(s.width_pct, 40);
    assert!(s.low_motion);
    let absent = read(&json!({ "panel": { "maxWidthPct": 50 } })).unwrap();
    assert_eq!(absent.width_pct, 28);
    assert!(!absent.low_motion);
    assert_eq!(PanelSettings::new(60, ImageMode::Auto, true).unwrap().width_pct, 28);
}

#[test]
fn width_pct_bounds_are_20_and_65() {
    for ok in [20, 65] {
        assert_eq!(read(&json!({ "panel": { "widthPct": ok } })).unwrap().width_pct, ok);
    }
    assert_eq!(key_of(&json!({ "panel": { "widthPct": 19 } })), "panel.widthPct");
    assert_eq!(key_of(&json!({ "panel": { "widthPct": 66 } })), "panel.widthPct");
    let msg = read(&json!({ "panel": { "widthPct": 66 } })).unwrap_err().to_string();
    assert!(msg.contains("panel.widthPct") && msg.contains("66"), "{msg}");
}

#[test]
fn width_pct_must_be_a_whole_number() {
    assert_eq!(key_of(&json!({ "panel": { "widthPct": "28" } })), "panel.widthPct");
    assert_eq!(key_of(&json!({ "panel": { "widthPct": 28.5 } })), "panel.widthPct");
    assert_eq!(key_of(&json!({ "panel": { "widthPct": null } })), "panel.widthPct");
}

#[test]
fn low_motion_must_be_a_bool() {
    assert_eq!(key_of(&json!({ "panel": { "lowMotion": "yes" } })), "panel.lowMotion");
    assert_eq!(key_of(&json!({ "panel": { "lowMotion": 1 } })), "panel.lowMotion");
}

#[test]
fn new_keys_leave_unknown_keys_ignored_and_builders_validate() {
    let s = read(&json!({ "panel": { "widthPct": 30, "lowMotion": false, "zoom": 2 } })).unwrap();
    assert_eq!((s.width_pct, s.low_motion), (30, false));

    let built = PanelSettings::default()
        .with_width_pct(65)
        .unwrap()
        .with_low_motion(true);
    assert_eq!((built.width_pct, built.low_motion), (65, true));
    let err = PanelSettings::default().with_width_pct(19).unwrap_err();
    assert_eq!(err.key, "panel.widthPct");
}

#[test]
fn browser_search_url_defaults_to_duckduckgo_and_reads_a_string() {
    assert_eq!(PanelSettings::default().search_url, "https://duckduckgo.com/?q={query}");
    let s = read(&json!({ "panel": { "browserSearchUrl": "https://s.test/?q={query}" } })).unwrap();
    assert_eq!(s.search_url, "https://s.test/?q={query}");
    // A string without {query} is kept as written: the URL bar falls back to the default when it searches.
    let odd = read(&json!({ "panel": { "browserSearchUrl": "nope" } })).unwrap();
    assert_eq!(odd.search_url, "nope");
    assert_eq!(
        read(&json!({ "panel": {} })).unwrap().search_url,
        PanelSettings::default().search_url
    );
    assert_eq!(
        key_of(&json!({ "panel": { "browserSearchUrl": 3 } })),
        "panel.browserSearchUrl"
    );
}
