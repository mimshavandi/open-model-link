//! What the host prints: the offer, the approval screen (spec 01 §1.4) and the list of grants.
//!
//! Everything an app declared is printed after `oml_proto::display::clean`, which removes
//! what could steer a terminal or hide text, and is labelled as declared by the app.

use std::fmt::Write;

use oml_host::time::rfc3339;
use oml_host::{Grant, Limits, PendingCapability, PendingView};
use oml_proto::display::shorten;
use oml_proto::offer::Offer;
use oml_proto::pairing::CheckPhrase;
use serde_json::Value;

/// The most characters shown of each thing an app declared, and the most capabilities and
/// models listed. A manifest can be 64 KiB: without limits it could scroll the host's own
/// lines off the screen.
const NAME_CHARS: usize = 80;
const PURPOSE_CHARS: usize = 300;
const ID_CHARS: usize = 64;
const CONSTRAINTS_CHARS: usize = 300;
const MAX_CAPABILITIES: usize = 12;
const MAX_MODELS: usize = 8;

/// A declared text for one line of the screen, cut to `max_chars`, or a stand-in when the
/// app gave none.
fn declared(value: &Value, max_chars: usize) -> String {
    let text = value
        .as_str()
        .map(|t| shorten(t, max_chars))
        .unwrap_or_default();
    if text.trim().is_empty() {
        "(not given)".to_owned()
    } else {
        text
    }
}

/// A capability id as the questions show it.
pub fn short_id(id: &str) -> String {
    shorten(id, ID_CHARS)
}

/// The capabilities the screen lists and asks about. Any beyond them are not shown, can't
/// be approved here, and so are refused.
pub fn shown(view: &PendingView) -> &[PendingCapability] {
    &view.capabilities[..view.capabilities.len().min(MAX_CAPABILITIES)]
}

/// The host's own lines about who is asking: what the app declared about itself, cut short
/// and labelled, then the app id and the check phrase.
fn who(view: &PendingView) -> String {
    let app = &view.manifest["app"];
    let mut out = String::new();
    let _ = writeln!(out, "Declared by the app, not verified:");
    let _ = writeln!(out, "  Name:      {}", declared(&app["name"], NAME_CHARS));
    let _ = writeln!(
        out,
        "  Developer: {}",
        declared(&app["developer"], NAME_CHARS)
    );
    let _ = writeln!(
        out,
        "  Purpose:   {}",
        declared(&view.manifest["purpose"], PURPOSE_CHARS)
    );
    let _ = writeln!(out, "App id: {}", view.app_id);
    let _ = writeln!(out, "Check phrase: {}", view.phrase);
    let _ = writeln!(
        out,
        "Go on only if the app shows the same check phrase. If it shows another, someone \
         else is asking: refuse."
    );
    out
}

/// The offer as a code to scan and as text to copy.
pub fn offer(offer: &Offer) -> Result<String, String> {
    let uri = offer.to_uri();
    let code = qrcode::QrCode::new(uri.as_bytes())
        .map_err(|e| format!("the offer does not fit a QR code: {e}"))?
        .render::<qrcode::render::unicode::Dense1x2>()
        .quiet_zone(true)
        .build();
    let mut out = String::new();
    let _ = writeln!(out, "{code}");
    let _ = writeln!(
        out,
        "Scan the code with the app, or copy this text into it:"
    );
    let _ = writeln!(out, "{uri}");
    let _ = writeln!(
        out,
        "It works once, until {}. Anyone who sees it before then can ask to pair, and you \
         still decide: nothing is granted until you approve here.",
        rfc3339(offer.expires_at)
    );
    Ok(out)
}

/// Everything 01 §1.4 has the host show before the user approves. What the app declared is
/// cut to a fixed length and a fixed number of entries, and the host's own lines about who
/// is asking come last, so they are on the screen whatever the manifest holds.
pub fn approval(view: &PendingView, limits: &Limits) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "\n=== An app asks to pair ===");
    let mut elsewhere = false;
    let _ = writeln!(out, "It asks for:");
    for capability in shown(view) {
        let declared_as = &capability.declared;
        let required = if declared_as["required"] == Value::Bool(true) {
            "required by the app"
        } else {
            "optional"
        };
        let _ = writeln!(
            out,
            "- {} ({}, {required})",
            declared(&declared_as["id"], ID_CHARS),
            declared(&declared_as["type"], ID_CHARS),
        );
        let _ = writeln!(
            out,
            "    Purpose (declared): {}",
            declared(&declared_as["purpose"], PURPOSE_CHARS)
        );
        match declared_as.get("constraints").filter(|c| !c.is_null()) {
            Some(constraints) => {
                let _ = writeln!(
                    out,
                    "    Constraints: {}",
                    shorten(&constraints.to_string(), CONSTRAINTS_CHARS)
                );
            }
            None => {
                let _ = writeln!(out, "    Constraints: none");
            }
        }
        if !capability.not_understood.is_empty() {
            let _ = writeln!(
                out,
                "    This host does not understand: {}. No model can be matched.",
                shorten(&capability.not_understood.join(", "), CONSTRAINTS_CHARS)
            );
        }
        if capability.models.is_empty() {
            let _ = writeln!(
                out,
                "    No model of this host meets it. If approved, it has no model for now."
            );
        }
        for model in capability.models.iter().take(MAX_MODELS) {
            let place = if model.runs_on_this_computer {
                "runs on this computer"
            } else {
                "RUNS ELSEWHERE, not on this computer"
            };
            let _ = writeln!(
                out,
                "    Model: {} ({place}; fit on this computer: not measured)",
                shorten(&model.id, ID_CHARS)
            );
        }
        if capability.models.len() > MAX_MODELS {
            let _ = writeln!(
                out,
                "    … and {} more models that meet it, bound too if you approve.",
                capability.models.len() - MAX_MODELS
            );
        }
        // Every model that would be bound counts, listed or not.
        elsewhere |= capability.models.iter().any(|m| !m.runs_on_this_computer);
    }
    let unshown = view.capabilities.len() - shown(view).len();
    if unshown > 0 {
        let _ = writeln!(
            out,
            "… and {unshown} more capabilities, not shown. They can't be approved here and \
             are refused."
        );
    }
    if elsewhere {
        let _ = writeln!(
            out,
            "\nSome of these models run somewhere other than this computer: what the app \
             sends to them leaves it."
        );
    } else {
        let _ = writeln!(out, "\nEvery model listed runs on this computer.");
    }
    let _ = writeln!(
        out,
        "Limits for this app: {} requests a minute, {} at once. No long jobs.",
        limits.requests_per_minute, limits.max_concurrent_requests
    );
    let _ = writeln!(
        out,
        "The request expires at {}.\n",
        rfc3339(view.expires_at)
    );
    out.push_str(&who(view));
    out
}

/// Printed right above the last question: what is about to be approved, and again who is
/// asking, in the host's own lines.
pub fn before_the_phrase(view: &PendingView, approved: usize, limits: &Limits) -> String {
    format!(
        "\nAbout to approve {approved} of {} capabilities, with {} requests a minute and {} \
         at once.\n{}",
        view.capabilities.len(),
        limits.requests_per_minute,
        limits.max_concurrent_requests,
        who(view)
    )
}

/// Whether what the user typed is the check phrase. Spaces don't count.
pub fn same_phrase(typed: &str, phrase: &CheckPhrase) -> bool {
    let digits = |text: &str| -> String { text.chars().filter(|c| !c.is_whitespace()).collect() };
    let typed = digits(typed);
    !typed.is_empty() && typed == digits(&phrase.to_string())
}

/// The live grants, one block each.
pub fn grants(grants: &[Grant]) -> String {
    if grants.is_empty() {
        return "No app is paired.\n".to_owned();
    }
    let mut out = String::new();
    for grant in grants {
        let _ = writeln!(out, "App id: {}", grant.app_id);
        let _ = writeln!(
            out,
            "  Name (declared by the app, not verified): {}",
            declared(&grant.manifest["app"]["name"], NAME_CHARS)
        );
        let _ = writeln!(out, "  Paired: {}", rfc3339(grant.created_at));
        match grant.expires_at {
            Some(at) => {
                let _ = writeln!(out, "  Ends:   {}", rfc3339(at));
            }
            None => {
                let _ = writeln!(out, "  Ends:   when revoked");
            }
        }
        for capability in &grant.capabilities {
            let models = if capability.models.is_empty() {
                "no model".to_owned()
            } else {
                shorten(&capability.models.join(", "), CONSTRAINTS_CHARS)
            };
            let _ = writeln!(
                out,
                "  - {} ({}): {models}",
                shorten(&capability.id, ID_CHARS),
                shorten(&capability.kind, ID_CHARS)
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use oml_host::Model;
    use oml_proto::EndpointId;
    use serde_json::json;

    fn view() -> PendingView {
        let host = EndpointId::from_bytes([1; 32]);
        let app = EndpointId::from_bytes([2; 32]);
        let model = |id: &str, here: bool| -> Model {
            serde_json::from_value(json!({"id": id, "type": "chat", "runs_on_this_computer": here}))
                .unwrap()
        };
        let manifest = json!({"oml": "0.1",
            "app": {"name": "Nice\u{1b}[2J App\u{202e}", "developer": ""},
            "purpose": "Writes\nletters."});
        PendingView {
            pending_id: "p1".into(),
            app_id: app,
            phrase: CheckPhrase::new(&host, &app, &[7; 16]),
            manifest,
            capabilities: vec![
                PendingCapability {
                    declared: json!({"id": "writer", "type": "chat", "purpose": "Wri\u{7}tes.",
                        "required": true, "constraints": {"languages": ["en"]}}),
                    models: vec![model("small", true), model("far", false)],
                    not_understood: vec![],
                },
                PendingCapability {
                    declared: json!({"id": "later", "type": "chat", "purpose": "Later."}),
                    models: vec![],
                    not_understood: vec!["x-new".into()],
                },
            ],
            expires_at: 1_800_000_000,
        }
    }

    #[test]
    fn the_approval_screen_shows_what_the_spec_lists_and_nothing_that_steers_a_terminal() {
        let view = view();
        let screen = approval(&view, &Limits::default());
        for expected in [
            "Declared by the app, not verified:",
            "Name:      Nice[2J App",
            "Developer: (not given)",
            "Purpose:   Writesletters.",
            &format!("Check phrase: {}", view.phrase),
            "- writer (chat, required by the app)",
            "Purpose (declared): Writes.",
            r#"Constraints: {"languages":["en"]}"#,
            "Model: small (runs on this computer; fit on this computer: not measured)",
            "Model: far (RUNS ELSEWHERE, not on this computer",
            "- later (chat, optional)",
            "This host does not understand: x-new.",
            "No model of this host meets it.",
            "Some of these models run somewhere other than this computer",
            "60 requests a minute, 2 at once",
        ] {
            assert!(
                screen.contains(expected),
                "missing {expected:?} in:\n{screen}"
            );
        }
        assert!(
            !screen.contains('\u{1b}') && !screen.contains('\u{202e}') && !screen.contains('\u{7}')
        );
    }

    #[test]
    fn a_huge_manifest_cannot_push_the_hosts_own_lines_off_the_screen() {
        let mut view = view();
        let long = "x".repeat(60_000);
        view.manifest["app"]["name"] = json!(long);
        view.manifest["app"]["developer"] = json!(long);
        view.manifest["purpose"] = json!(long);
        let one = PendingCapability {
            declared: json!({"id": long, "type": long, "purpose": long, "constraints": {"x-pad": long}}),
            models: (0..50)
                .map(|n| serde_json::from_value(json!({"id": format!("m{n}"), "type": "chat", "runs_on_this_computer": n != 40})).unwrap())
                .collect(),
            not_understood: vec![long.clone(); 20],
        };
        view.capabilities = vec![one; 200];
        let limits = Limits::default();
        let screen = approval(&view, &limits);

        // Bounded, however much the app sent: in characters and in lines.
        assert!(
            screen.chars().count() < 30_000,
            "{}",
            screen.chars().count()
        );
        assert!(screen.lines().count() < 200, "{}", screen.lines().count());
        assert!(screen.lines().all(|line| line.chars().count() < 600));
        assert!(screen.contains("[59920 more characters not shown]"));
        assert!(screen.contains("… and 188 more capabilities, not shown."));
        assert!(screen.contains("… and 42 more models that meet it"));
        // A model that runs elsewhere is said even when it is among those not listed.
        assert!(screen.contains("Some of these models run somewhere other than this computer"));
        assert_eq!(shown(&view).len(), 12);

        // The host's own lines are the last ones, here and above the last question.
        let app_id = format!("App id: {}", view.app_id);
        let phrase = format!("Check phrase: {}", view.phrase);
        for text in [screen, before_the_phrase(&view, 12, &limits)] {
            let lines: Vec<&str> = text.lines().collect();
            let tail = &lines[lines.len() - 7..];
            assert_eq!(tail[0], "Declared by the app, not verified:");
            assert!(tail[1].starts_with("  Name:      xxxx") && tail[1].ends_with("not shown]"));
            assert_eq!(tail[4], app_id);
            assert_eq!(tail[5], phrase);
            assert!(tail[6].starts_with("Go on only if the app shows the same check phrase."));
        }
    }

    #[test]
    fn only_the_check_phrase_itself_approves() {
        let phrase = view().phrase;
        let shown = phrase.to_string();
        assert!(same_phrase(&shown, &phrase));
        assert!(same_phrase(
            &format!("  {}\n", shown.replace(' ', "")),
            &phrase
        ));
        for wrong in ["", " ", "y", "yes", "000 000 0", &shown[1..]] {
            assert!(!same_phrase(wrong, &phrase), "{wrong:?}");
        }
    }

    #[test]
    fn an_offer_is_shown_as_a_code_and_as_text() {
        let text = format!(
            "oml:pair?v=0.1&h={}&s=AAECAwQFBgcICQoLDA0ODw&e=4102444800&a=192.168.1.20%3A4433",
            "ab".repeat(32)
        );
        let shown = offer(&Offer::parse(&text).unwrap()).unwrap();
        assert!(shown.lines().any(|line| line == text), "{shown}");
        assert!(shown.contains('█') || shown.contains('▀') || shown.contains('▄'));
        assert!(shown.contains("2100-01-01T00:00:00Z"));
    }

    #[test]
    fn the_list_of_grants_names_each_app_as_declared() {
        assert_eq!(grants(&[]), "No app is paired.\n");
    }
}
