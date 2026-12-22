//! Why a PC was not reached, in the player's language, for the PC's details page. The engine says
//! it in English (`rubylight_traverse::path::failure_message`), and what to do is read from those
//! words (`nightjar_core::internet::path_failure`), so they are taken apart only where they show.

use nightjar_policy::internet_path::InternetPath;

use crate::strings::tr;

/// `words` of a poll that no path of the PC answered: a line for each path that was tried and what
/// came of it, or the translated words when they are about something else.
pub fn unreachable_text(words: &str) -> String {
    let Some(paths) = tried_paths(words) else {
        return tr(words).to_owned();
    };
    paths
        .map(|(path, outcome)| format!("{}: {}", tr(path.label()), outcome_text(outcome)))
        .join("\n")
}

/// The paths of a `failure_message` with the English outcome of each. A reason can hold a
/// semicolon of its own, so the names of the paths tell where one starts.
fn tried_paths(words: &str) -> Option<[(InternetPath, &str); 4]> {
    let list = words
        .strip_prefix("The PC could not be reached. Tried the local network: ")?
        .strip_suffix('.')?;
    let (lan, list) = list.split_once("; IPv6: ")?;
    let (ipv6, list) = list.split_once("; a forwarded port: ")?;
    let (mapped, punched) = list.split_once("; a direct internet path: ")?;
    Some([
        (InternetPath::Lan, lan),
        (InternetPath::Ipv6, ipv6),
        (InternetPath::MappedIpv4, mapped),
        (InternetPath::Punched, punched),
    ])
}

fn outcome_text(outcome: &str) -> &str {
    match outcome {
        "no answer"
        | "the PC did not answer"
        | "the PC did not answer in time"
        | "the PC did not answer over the direct path" => tr("No answer"),
        "no address known" | "the PC has no public IPv6 address known to this device" => {
            tr("No address known")
        }
        "the PC reported none" => tr("Not set up"),
        "connect once on the PC's network with Play over the internet on" => {
            tr("Not set up. Open Nightjar once at home with Play over the internet on.")
        }
        "Play over the internet is off in Nightjar's settings" => {
            tr("Play over the internet is off in Nightjar’s settings.")
        }
        "Play over the internet is off on the PC" => tr("Play over the internet is off on the PC."),
        "this device's network blocks UDP to the internet" => {
            tr("This network doesn’t let a direct connection through.")
        }
        "both networks give each destination another port (symmetric NAT), so no direct path opens; forward the ports on the PC's router, or use IPv6" => {
            tr(
                "Neither network lets a direct connection through. Forward the ports on the PC’s router, or use IPv6.",
            )
        }
        "this device's record could not be stored in the DHT, so the PC could not answer" => {
            tr("The PC couldn’t be told that this device wants to connect.")
        }
        "the PC's record was not found: the PC may be off or asleep, or Play over the internet is off on it" => {
            tr(
                "The PC isn’t online. It may be off or asleep, or Play over the internet is off on it.",
            )
        }
        "the PC did not answer: it may be off or asleep, or its network blocks the path" => tr(
            "No answer. The PC may be off or asleep, or its network doesn’t let the connection in.",
        ),
        // The system's own words, or a sentence of the poll that has a translation.
        other => tr(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::strings::{Lang, with_lang};

    #[test]
    fn every_path_has_its_own_line_in_the_players_language() {
        let words = "The PC could not be reached. Tried the local network: no answer; IPv6: the PC has no public IPv6 address known to this device; a forwarded port: the PC reported none; a direct internet path: both networks give each destination another port (symmetric NAT), so no direct path opens; forward the ports on the PC's router, or use IPv6.";
        assert_eq!(
            unreachable_text(words),
            "Local network: No answer\nInternet (IPv6): No address known\nInternet (forwarded port): Not set up\nInternet (direct path): Neither network lets a direct connection through. Forward the ports on the PC’s router, or use IPv6."
        );
        with_lang(Lang::De, || {
            let german = unreachable_text(words);
            assert_eq!(german.lines().count(), 4, "{german}");
            assert!(german.starts_with("Lokales Netzwerk: "), "{german}");
            assert!(!german.contains("No answer") && !german.contains("Tried"));
        });
    }

    #[test]
    fn other_words_are_translated_or_kept_whole() {
        assert_eq!(
            unreachable_text("No route to host (os error 113)"),
            "No route to host (os error 113)"
        );
        with_lang(Lang::De, || {
            assert_eq!(
                unreachable_text("The PC did not answer."),
                "Der PC hat nicht geantwortet."
            );
            // What the PC said over the direct path, with a full stop of its own.
            let last = "The PC could not be reached. Tried the local network: no address known; IPv6: no answer; a forwarded port: no answer; a direct internet path: The PC did not answer..";
            assert!(unreachable_text(last).ends_with(": Der PC hat nicht geantwortet."));
        });
    }
}
