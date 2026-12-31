//! What the host prints: the offer, the approval screen (spec 01 §1.4) and the list of grants.
//!
//! Everything an app declared is printed after `oml_proto::display::clean`, which removes
//! what could steer a terminal or hide text, and is labelled as declared by the app.

use std::fmt::Write;

use oml_host::time::rfc3339;
use oml_host::{Grant, Limits, PendingView};
use oml_proto::display::clean;
use oml_proto::offer::Offer;
use oml_proto::pairing::CheckPhrase;
use serde_json::Value;

/// A declared text for one line of the screen, or a stand-in when the app gave none.
fn declared(value: &Value) -> String {
    let text = value.as_str().map(clean).unwrap_or_default();
    if text.trim().is_empty() {
        "(not given)".to_owned()
    } else {
        text
    }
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

/// Everything 01 §1.4 has the host show before the user approves.
pub fn approval(view: &PendingView, limits: &Limits) -> String {
    let mut out = String::new();
    let app = &view.manifest["app"];
    let _ = writeln!(out, "\n=== An app asks to pair ===");
    let _ = writeln!(out, "Declared by the app, not verified:");
    let _ = writeln!(out, "  Name:      {}", declared(&app["name"]));
    let _ = writeln!(out, "  Developer: {}", declared(&app["developer"]));
    let _ = writeln!(out, "  Purpose:   {}", declared(&view.manifest["purpose"]));
    let _ = writeln!(out, "App id: {}", view.app_id);
    let _ = writeln!(out, "Check phrase: {}", view.phrase);
    let _ = writeln!(
        out,
        "Go on only if the app shows the same check phrase. If it shows another, someone \
         else is asking: refuse."
    );
    let mut elsewhere = false;
    let _ = writeln!(out, "\nIt asks for:");
    for capability in &view.capabilities {
        let declared_as = &capability.declared;
        let required = if declared_as["required"] == Value::Bool(true) {
            "required by the app"
        } else {
            "optional"
        };
        let _ = writeln!(
            out,
            "- {} ({}, {required})",
            declared(&declared_as["id"]),
            declared(&declared_as["type"]),
        );
        let _ = writeln!(
            out,
            "    Purpose (declared): {}",
            declared(&declared_as["purpose"])
        );
        match declared_as.get("constraints").filter(|c| !c.is_null()) {
            Some(constraints) => {
                let _ = writeln!(out, "    Constraints: {}", clean(&constraints.to_string()));
            }
            None => {
                let _ = writeln!(out, "    Constraints: none");
            }
        }
        if !capability.not_understood.is_empty() {
            let names: Vec<String> = capability.not_understood.iter().map(|n| clean(n)).collect();
            let _ = writeln!(
                out,
                "    This host does not understand: {}. No model can be matched.",
                names.join(", ")
            );
        }
        if capability.models.is_empty() {
            let _ = writeln!(
                out,
                "    No model of this host meets it. If approved, it has no model for now."
            );
        }
        for model in &capability.models {
            let place = if model.runs_on_this_computer {
                "runs on this computer"
            } else {
                elsewhere = true;
                "RUNS ELSEWHERE, not on this computer"
            };
            let _ = writeln!(
                out,
                "    Model: {} ({place}; fit on this computer: not measured)",
                clean(&model.id)
            );
        }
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
    let _ = writeln!(out, "The request expires at {}.", rfc3339(view.expires_at));
    out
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
            declared(&grant.manifest["app"]["name"])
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
                capability
                    .models
                    .iter()
                    .map(|m| clean(m))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let _ = writeln!(
                out,
                "  - {} ({}): {models}",
                clean(&capability.id),
                clean(&capability.kind)
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use oml_host::{Model, PendingCapability};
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
