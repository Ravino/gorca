#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::wildcard_enum_match_arm
)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! ADR-0032 IP-3 over the web layer: pinned focus mode, session suspension by the mode toggle,
//! Site before App precedence, the App fallback of a document and the toggle's site/app names.

use std::sync::Arc;
use std::time::Duration;

use gorca_config::InputProfileEdit;
use gorca_config::input_profile::{InputMode, InputProfiles, ProfileKey, app_key};
use gorca_config::profiles::SiteAddress;
use gorca_input_api::{Chord, ModeKind, Modifiers};

use super::*;
use crate::mode::HatchGrabs;
use crate::reader::ReaderEffects;
use crate::{
    ConfigRequest, ControlMsg, InputProfileOutcome, InputProfileSaved, ReaderEffect, ReaderMsg,
    SettingsMsg,
};

fn app_key_of(name: &str) -> ProfileKey {
    app_key(None, name)
}

fn profile_map(entries: &[(ProfileKey, InputMode)]) -> InputProfiles {
    let mut m = InputProfiles::new();
    for (k, mode) in entries {
        m.insert(k.clone(), *mode);
    }
    m
}

fn cues(fx: &ReaderEffects) -> Vec<gorca_output_api::CueId> {
    fx.iter()
        .filter_map(|e| match e {
            ReaderEffect::Cue(c) => Some(*c),
            _ => None,
        })
        .collect()
}

fn sync(r: &mut Rig) -> ReaderEffects {
    r.now += Duration::from_millis(50);
    r.reader.handle(ReaderMsg::Timer, r.now)
}

fn site_rig(url: &str) -> Rig {
    let mut r = rig();
    r.reader
        .dir
        .set_app_name(app(), Some(&Arc::<str>::from("Browser")));
    let site = SiteAddress::parse(url).unwrap();
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::Site {
            doc: DocId(1),
            site: Some(site),
        }),
        r.now,
    );
    r
}

fn set_site(r: &mut Rig, url: Option<&str>) -> ReaderEffects {
    let site = url.map(|u| SiteAddress::parse(u).unwrap());
    r.now += Duration::from_millis(50);
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::Site {
            doc: DocId(1),
            site,
        }),
        r.now,
    )
}

fn save_req(fx: &ReaderEffects) -> (u64, &InputProfileEdit) {
    fx.iter()
        .find_map(|e| match e {
            ReaderEffect::Config(ConfigRequest::SaveInputProfile(r)) => Some((r.id, &r.edit)),
            _ => None,
        })
        .expect("a SaveInputProfile request")
}

fn answer(r: &mut Rig, id: u64, profiles: Option<InputProfiles>) -> ReaderEffects {
    r.reader.handle(
        ReaderMsg::Control(ControlMsg::Settings(SettingsMsg::InputProfileSaved(
            Arc::new(InputProfileSaved {
                id,
                outcome: InputProfileOutcome::Written,
                profiles,
            }),
        ))),
        r.now,
    )
}

fn hatches() -> Vec<HatchGrabs> {
    [ModeKind::Focus, ModeKind::Browse, ModeKind::Review]
        .into_iter()
        .map(|mode| HatchGrabs {
            mode,
            plain: vec![Chord {
                keysym: 0xffc1,
                modifiers: Modifiers::CONTROL | Modifiers::MOD1,
            }],
            exact: vec![],
        })
        .collect()
}

fn arm_keys(r: &mut Rig) {
    r.reader.keys.commands = vec![Chord {
        keysym: 0xff54,
        modifiers: Modifiers::empty(),
    }];
    r.reader.keys.hatch = hatches();
}

#[test]
fn a_pinned_document_enters_pinned_focus_and_ignores_the_auto_rules() {
    let mut r = rig();
    arm_keys(&mut r);
    r.reader
        .dir
        .set_app_name(app(), Some(&Arc::<str>::from("Browser")));
    let key = app_key_of("Browser");
    r.reader
        .cmd
        .input_profiles
        .insert(key.clone(), InputMode::PinFocus);
    let fx = r.focus(1006);
    assert!(
        matches!(
            r.mode(),
            WebMode::Focus {
                cause: FocusCause::Pinned,
                ..
            }
        ),
        "{:?}",
        r.mode()
    );
    assert_eq!(r.reader.mode(), Mode::Focus);
    assert_eq!(cues(&fx), [gorca_output_api::CueId::InputPinned]);
    assert!(r.reader.cmd.input_pin_active);
    // The pinned grab set is exactly the gorca chords and hatch chords of the mode: the
    // ordinary command chord (Down) is not grabbed.
    let set = r.reader.current_grabs();
    assert!(set.modifiers.is_empty());
    assert!(
        set.chords
            .iter()
            .any(|c| c.keysym == 0xffc1 && c.modifiers == (Modifiers::CONTROL | Modifiers::MOD1))
    );
    assert!(
        set.chords.iter().all(|c| c.keysym != 0xff54),
        "ordinary command chords reach the page: {:?}",
        set.chords
    );
    assert!(!set.grab_all);
    // Focus on an editable field normally enters auto focus mode; the pin keeps Pinned.
    let fx = r.focus(1014);
    assert!(
        matches!(
            r.mode(),
            WebMode::Focus {
                cause: FocusCause::Pinned,
                ..
            }
        ),
        "{:?}",
        r.mode()
    );
    assert!(cues(&fx).is_empty(), "still in the same pinned scope");
    // Escape normally leaves auto focus; pinned ignores it.
    let _ = r.key(CoreCmd::BrowseEscape);
    assert!(
        matches!(
            r.mode(),
            WebMode::Focus {
                cause: FocusCause::Pinned,
                ..
            }
        ),
        "{:?}",
        r.mode()
    );
    // Focus back on a link: still Pinned, no repeated cue.
    let fx = r.focus(1006);
    assert!(matches!(
        r.mode(),
        WebMode::Focus {
            cause: FocusCause::Pinned,
            ..
        }
    ));
    assert!(cues(&fx).is_empty());
    // The App profile of the document also covers all its pages; the explain line names it.
    assert_eq!(
        r.reader.input_profile_explain().as_deref(),
        Some("input profile: pinned focus for application Browser (name:Browser)")
    );
}

#[test]
fn a_site_profile_pins_the_origin_ignoring_the_path_and_site_beats_app() {
    let mut r = site_rig("https://term.example.org/docs/page?q=1");
    let site = ProfileKey::site("https://term.example.org").unwrap();
    r.reader
        .cmd
        .input_profiles
        .insert(site.clone(), InputMode::PinFocus);
    r.focus(1006);
    assert!(
        matches!(
            r.mode(),
            WebMode::Focus {
                cause: FocusCause::Pinned,
                ..
            }
        ),
        "{:?}",
        r.mode()
    );
    assert_eq!(
        r.reader.input_profile_explain().as_deref(),
        Some("input profile: pinned focus for site https://term.example.org")
    );
    // Site before App: an App pin does not beat a Site addon-keys-off profile.
    let mut r = site_rig("https://term.example.org/docs/page");
    let site = ProfileKey::site("https://term.example.org").unwrap();
    let app = app_key_of("Browser");
    r.reader
        .cmd
        .input_profiles
        .insert(app.clone(), InputMode::PinFocus);
    r.reader
        .cmd
        .input_profiles
        .insert(site.clone(), InputMode::AddonKeysOff);
    r.focus(1006);
    assert!(matches!(r.mode(), WebMode::Browse { .. }), "{:?}", r.mode());
    assert!(r.reader.cmd.input_addon_off);
    assert!(!r.reader.cmd.input_pin_active);
    // And a Site pin beats an App addon-keys-off profile.
    let mut r = site_rig("https://term.example.org/docs/page");
    r.reader
        .cmd
        .input_profiles
        .insert(app, InputMode::AddonKeysOff);
    r.reader
        .cmd
        .input_profiles
        .insert(site, InputMode::PinFocus);
    r.focus(1006);
    assert!(
        matches!(
            r.mode(),
            WebMode::Focus {
                cause: FocusCause::Pinned,
                ..
            }
        ),
        "{:?}",
        r.mode()
    );
    assert!(r.reader.cmd.input_pin_active);
    assert!(!r.reader.cmd.input_addon_off);
}

#[test]
fn the_mode_toggle_suspends_a_pin_and_again_re_pins_with_one_cue() {
    let mut r = rig();
    arm_keys(&mut r);
    r.reader
        .dir
        .set_app_name(app(), Some(&Arc::<str>::from("Browser")));
    let key = app_key_of("Browser");
    r.reader
        .cmd
        .input_profiles
        .insert(key.clone(), InputMode::PinFocus);
    r.focus(1006);
    assert!(matches!(
        r.mode(),
        WebMode::Focus {
            cause: FocusCause::Pinned,
            ..
        }
    ));
    // gorca+Space in the pinned scope: suspend, sticky browse, normal grabs, spoken word.
    let fx = r.key(CoreCmd::BrowseToggle);
    assert_eq!(spoken(&fx), ["Pin suspended"]);
    assert!(cues(&fx).is_empty());
    assert!(
        matches!(r.mode(), WebMode::Browse { sticky: true, .. }),
        "{:?}",
        r.mode()
    );
    assert!(!r.reader.cmd.input_pin_active);
    assert!(r.reader.cmd.input_suspended.contains(&key));
    // The ordinary browse grabs are back: Down is grabbed, the pinned set is not used.
    let set = r.reader.current_grabs();
    assert!(
        set.chords.iter().any(|c| c.keysym == 0xff54),
        "normal browse grabs: {:?}",
        set.chords
    );
    // A later message does not re-pin while suspended; moving in the document stays browse.
    let fx = sync(&mut r);
    assert!(cues(&fx).is_empty());
    assert!(matches!(r.mode(), WebMode::Browse { sticky: true, .. }));
    r.focus(1002);
    assert!(matches!(r.mode(), WebMode::Browse { .. }), "{:?}", r.mode());
    assert!(!r.reader.cmd.input_pin_active);
    // gorca+Space again: re-pin, one cue, no "Pin suspended".
    let fx = r.key(CoreCmd::BrowseToggle);
    assert_eq!(cues(&fx), [gorca_output_api::CueId::InputPinned]);
    assert!(
        spoken(&fx).iter().all(|s| s != "Pin suspended"),
        "{:?}",
        spoken(&fx)
    );
    assert!(
        matches!(
            r.mode(),
            WebMode::Focus {
                cause: FocusCause::Pinned,
                ..
            }
        ),
        "{:?}",
        r.mode()
    );
    assert!(r.reader.cmd.input_pin_active);
    assert!(!r.reader.cmd.input_suspended.contains(&key));
    let set = r.reader.current_grabs();
    assert!(set.chords.iter().all(|c| c.keysym != 0xff54));
    // A hand edit that removes the profile ends the suspension state too.
    let _ = r.key(CoreCmd::BrowseToggle);
    assert!(r.reader.cmd.input_suspended.contains(&key));
    r.reader.cmd.input_profiles.remove(&key);
    let fx = sync(&mut r);
    assert!(!r.reader.cmd.input_suspended.contains(&key));
    assert!(cues(&fx).is_empty());
}

#[test]
fn suspension_does_not_apply_to_addon_keys_off() {
    let mut r = rig();
    r.reader
        .dir
        .set_app_name(app(), Some(&Arc::<str>::from("Browser")));
    let key = app_key_of("Browser");
    r.reader
        .cmd
        .input_profiles
        .insert(key, InputMode::AddonKeysOff);
    r.focus(1006);
    assert!(matches!(r.mode(), WebMode::Browse { .. }), "{:?}", r.mode());
    let fx = r.key(CoreCmd::BrowseToggle);
    assert!(
        spoken(&fx).iter().all(|s| s != "Pin suspended"),
        "{:?}",
        spoken(&fx)
    );
    assert!(
        matches!(
            r.mode(),
            WebMode::Focus {
                cause: FocusCause::Manual,
                ..
            }
        ),
        "the normal mode toggle runs: {:?}",
        r.mode()
    );
    assert!(r.reader.cmd.input_suspended.is_empty());
}

#[test]
fn the_toggle_names_the_site_host_and_the_app_with_all_its_pages() {
    // A document with a site address: the key is the origin, the name is the host.
    let mut r = site_rig("https://term.example.org/docs");
    r.focus(1006);
    let fx = r.key(CoreCmd::InputProfileToggle);
    let (id, edit) = save_req(&fx);
    let site = ProfileKey::site("https://term.example.org").unwrap();
    assert!(
        matches!(edit, InputProfileEdit::Set(k, InputMode::PinFocus) if *k == site),
        "the site origin is the primary key"
    );
    let fx = answer(
        &mut r,
        id,
        Some(profile_map(&[(site.clone(), InputMode::PinFocus)])),
    );
    assert_eq!(spoken(&fx), ["Focus mode pinned for term.example.org"]);
    assert!(cues(&fx).is_empty(), "the confirmation is not a report cue");
    assert!(
        matches!(
            r.mode(),
            WebMode::Focus {
                cause: FocusCause::Pinned,
                ..
            }
        ),
        "{:?}",
        r.mode()
    );
    assert!(r.reader.cmd.input_pin_active);
    // Already pinned: the next toggle removes it and returns to browse.
    let fx = r.key(CoreCmd::InputProfileToggle);
    let (id, edit) = save_req(&fx);
    assert!(matches!(edit, InputProfileEdit::Remove(k) if *k == site));
    let fx = answer(&mut r, id, Some(InputProfiles::new()));
    assert_eq!(spoken(&fx), ["Input profile removed for term.example.org"]);
    assert!(
        matches!(r.mode(), WebMode::Browse { sticky: false, .. }),
        "{:?}",
        r.mode()
    );
    assert!(cues(&fx).is_empty());
    // No site address: the App profile of the document says "all its pages".
    let mut r = rig();
    r.reader
        .dir
        .set_app_name(app(), Some(&Arc::<str>::from("Browser")));
    let app_key = app_key_of("Browser");
    r.focus(1006);
    let fx = r.key(CoreCmd::InputProfileToggle);
    let (id, edit) = save_req(&fx);
    assert!(
        matches!(edit, InputProfileEdit::Set(k, InputMode::PinFocus) if *k == app_key),
        "the app key covers the document"
    );
    let fx = answer(
        &mut r,
        id,
        Some(profile_map(&[(app_key.clone(), InputMode::PinFocus)])),
    );
    assert_eq!(
        spoken(&fx),
        ["Focus mode pinned for Browser, all its pages"]
    );
    assert!(cues(&fx).is_empty());
    assert!(matches!(
        r.mode(),
        WebMode::Focus {
            cause: FocusCause::Pinned,
            ..
        }
    ));
    // Removing it names the application the same way.
    let fx = r.key(CoreCmd::InputProfileToggle);
    let (id, edit) = save_req(&fx);
    assert!(matches!(edit, InputProfileEdit::Remove(k) if *k == app_key));
    let fx = answer(&mut r, id, Some(InputProfiles::new()));
    assert_eq!(
        spoken(&fx),
        ["Input profile removed for Browser, all its pages"]
    );
    assert!(matches!(r.mode(), WebMode::Browse { .. }), "{:?}", r.mode());
    // The web focus on a secret field is not available for the toggle.
    let mut r = rig_with(secret_page());
    r.reader
        .dir
        .set_app_name(app(), Some(&Arc::<str>::from("Browser")));
    r.focus(1014);
    let fx = r.key(CoreCmd::InputProfileToggle);
    assert_eq!(spoken(&fx), ["Not available here"]);
    assert!(fx.iter().all(|e| !matches!(e, ReaderEffect::Config(_))));
}

fn secret_page() -> Vec<DocDelta> {
    let mut page = super::page();
    for d in &mut page {
        if let DocDelta::Upsert(nodes) = d {
            for n in nodes {
                if n.role == Role::TextEntry && n.name.as_deref() == Some("Name") {
                    n.role = Role::PasswordEntry;
                    n.name = Some(Arc::from("Password"));
                }
            }
        }
    }
    page
}

#[test]
fn a_site_address_appearing_later_pins_and_removing_it_unpins_and_announces_on_reentry() {
    let mut r = rig();
    r.reader
        .dir
        .set_app_name(app(), Some(&Arc::<str>::from("Browser")));
    let site = ProfileKey::site("https://term.example.org").unwrap();
    r.reader
        .cmd
        .input_profiles
        .insert(site, InputMode::PinFocus);
    // No site address yet: the focus is a native app scope without a profile.
    r.focus(1006);
    assert!(matches!(r.mode(), WebMode::Browse { .. }), "{:?}", r.mode());
    assert!(!r.reader.cmd.input_pin_active);
    // The document reports its origin: the next message pins it and plays the cue.
    let fx = set_site(&mut r, Some("https://term.example.org/docs"));
    assert_eq!(cues(&fx), [gorca_output_api::CueId::InputPinned]);
    assert!(matches!(
        r.mode(),
        WebMode::Focus {
            cause: FocusCause::Pinned,
            ..
        }
    ));
    // A navigation that drops the address leaves the site scope: browse, no cue.
    let fx = set_site(&mut r, None);
    assert!(cues(&fx).is_empty());
    assert!(matches!(r.mode(), WebMode::Browse { .. }), "{:?}", r.mode());
    assert!(!r.reader.cmd.input_pin_active);
    // Back to the site: one cue again.
    let fx = set_site(&mut r, Some("https://term.example.org/other"));
    assert_eq!(cues(&fx), [gorca_output_api::CueId::InputPinned]);
    assert!(matches!(
        r.mode(),
        WebMode::Focus {
            cause: FocusCause::Pinned,
            ..
        }
    ));
}

#[test]
fn direct_input_pinned_cue_follows_sounds_enabled() {
    let mut r = rig();
    arm_keys(&mut r);
    r.reader
        .dir
        .set_app_name(app(), Some(&Arc::<str>::from("Browser")));
    let key = app_key_of("Browser");
    r.reader.cmd.input_profiles.insert(key, InputMode::PinFocus);
    std::sync::Arc::make_mut(&mut r.reader.cmd.effective)
        .sounds
        .enabled = false;
    let fx = r.focus(1006);
    assert!(matches!(
        r.mode(),
        WebMode::Focus {
            cause: FocusCause::Pinned,
            ..
        }
    ));
    assert!(
        cues(&fx).is_empty(),
        "the direct InputPinned cue is gated by sounds.enabled"
    );
}
