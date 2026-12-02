use crate::run::event::Event;
use crate::run::journal::Entry;
use crate::run::model::{Answer, Claim};
use crate::suite::config::Platform;

/// A wait for a busy Mac this long is told to the coordinator; a shorter one is only a note in the record.
const LONG_HOST_WAIT_MS: u64 = 3 * 60_000;

/// Picks out of the journal what needs the coordinator, for `soundcheck attention` (SA-1051). The server dispatches,
/// restarts devices and has claims reviewed by itself, so that's little: the run paused, a claim no reviewer settled,
/// an `install_build` ending, a restart that failed, a spec filed BLOCKED because its reset kept failing, a long wait
/// for a busy Mac.
#[derive(Default)]
pub struct Attention {
    /// Platforms whose `install_build` is under way: only their builds are news, not the ones a run logs at its start.
    installing: std::collections::HashSet<Platform>,
    /// Platforms whose restart has failed and not yet worked: the server tries again every minute, and the
    /// coordinator hears of the first failure only.
    down: std::collections::HashSet<Platform>,
}

impl Attention {
    /// The entry's line if the coordinator should hear of it. Every entry goes through, in order, wanted or not.
    pub fn of(&mut self, entry: &Entry) -> Option<String> {
        let wanted = match &entry.event {
            Event::InstallStarted { platform } => {
                self.installing.insert(*platform);
                false
            }
            Event::BuildInstalled { platform, .. } => self.installing.remove(platform),
            Event::InstallFailed { platform, .. } => {
                self.installing.remove(platform);
                true
            }
            Event::RestartFailed { platform, .. } => self.down.insert(*platform),
            Event::DeviceRestarted { platform, .. } => {
                self.down.remove(platform);
                false
            }
            // The coordinator's own pause is no news to it; the server's is.
            Event::Paused { reason } => reason.starts_with(super::orchestrate::PAUSED_BY_SERVER),
            Event::Reviewer {
                unsettled: Some(_), ..
            } => true,
            // Filed BLOCKED by the harness, not the app: a seed that throws does this to every spec that uses it.
            Event::ResetFailed { .. } => true,
            // Journalled once, by the dispatch that ends the wait, so there's no tick to count.
            Event::HostBusy { waited_ms, .. } => *waited_ms >= LONG_HOST_WAIT_MS,
            // `interrupted` leaves nothing to do: the row is queued again without using an attempt, and when a tester
            // that couldn't run caused it, the pause that follows is what the coordinator hears.
            Event::Interrupted { .. } => false,
            _ => false,
        };
        wanted.then(|| summary(entry))
    }

    /// Whether the entry may have filed the run's last row, which is worth asking the server about.
    pub fn may_end_the_work(entry: &Entry) -> bool {
        matches!(
            entry.event,
            Event::Posted { .. }
                | Event::Reviewed { .. }
                | Event::FindReviewed { .. }
                | Event::Stalled { .. }
                | Event::ResetFailed { .. }
        )
    }
}

/// One plain line per journal entry, for `soundcheck events` and the lines `soundcheck attention` prints.
pub fn summary(entry: &Entry) -> String {
    let what = match &entry.event {
        Event::Dispatched {
            spec,
            platform,
            attempt,
            verify,
            reset_ms,
            ..
        } => format!(
            "dispatched {spec} on {platform} (attempt {attempt}{}{})",
            if verify.is_some() {
                ", verification"
            } else {
                ""
            },
            reset_ms.map_or(String::new(), |ms| format!(
                ", after a {:.1} s reset",
                ms as f64 / 1000.0
            ))
        ),
        Event::Judged { token, judgment } => format!(
            "{token} judged outcome {}: {}",
            judgment.outcome,
            match judgment.answer {
                Answer::Held => "held",
                Answer::Failed => "failed",
                Answer::Unsure => "unsure",
                Answer::CouldntCheck => "couldn't check",
            }
        ),
        Event::Posted {
            token,
            posted,
            unprobed,
            find_ids,
            ..
        } => {
            let outcome = match posted.claim() {
                Claim::Pass if *unprobed => "PASS without trying its probes: needs review",
                Claim::Pass => "PASS: filed",
                Claim::Fail => "FAIL: needs review",
                Claim::Blocked => "BLOCKED: needs review",
                Claim::Unsure => "Unsure: needs review",
            };
            let finds = match posted.side_finds.len() {
                0 => String::new(),
                // Journals from before side finds carried their ids.
                n if find_ids.len() != n => format!("; {n} side find(s) need review"),
                n => format!(
                    "; {n} side find(s) need review: {}",
                    find_ids
                        .iter()
                        .zip(&posted.side_finds)
                        .map(|(id, f)| format!("id {id}: {}", f.summary))
                        .collect::<Vec<_>>()
                        .join("; ")
                ),
            };
            format!("{token} posted {outcome}{finds}")
        }
        Event::Reviewed {
            spec,
            platform,
            call,
            reason,
            ..
        } => format!(
            "reviewed {spec} on {platform}: {} ({reason})",
            serde_json::to_value(call)
                .ok()
                .and_then(|v| v.get("call").and_then(|c| c.as_str()).map(str::to_string))
                .unwrap_or_default()
        ),
        Event::FindReviewed { id, title, .. } => match title {
            Some(title) => format!("side find {id} is a finding: {title}"),
            None => format!("side find {id} isn't a problem"),
        },
        Event::DeviceHealth {
            spec,
            platform,
            degraded,
            busy,
            facts,
            ..
        } => {
            if degraded.is_empty() && !busy.is_empty() {
                format!(
                    "{platform} healthy after {spec}, but the Mac is busy ({}): the next spec waits for it",
                    busy.join(", ")
                )
            } else if degraded.is_empty() {
                format!("{platform} healthy after {spec}: {}", facts.join(", "))
            } else {
                format!(
                    "{platform} DEGRADED after {spec}: {} (restarting before the next spec)",
                    degraded.join(", ")
                )
            }
        }
        Event::DeviceRestarted {
            platform, reason, ..
        } => format!("{platform} restarted: {reason}"),
        Event::RestartFailed {
            platform, error, ..
        } => format!("{platform} restart failed: {error} (held; tried again within a minute)"),
        Event::HostBusy {
            platform,
            spec,
            reason,
            waited_ms,
            settled,
        } => format!(
            "{platform} waited {} s for the Mac before {spec} ({reason}){}",
            waited_ms / 1000,
            if *settled {
                ""
            } else {
                "; the Mac didn't settle, so specs go ahead anyway"
            }
        ),
        Event::EvidenceCaptured {
            spec,
            platform,
            files,
            ..
        } => format!(
            "evidence saved for {spec} on {platform}: {}",
            files.join(", ")
        ),
        Event::Preflight { checks } => format!("ready to run: {}", checks.join("; ")),
        Event::Interrupted { token } => format!(
            "{token} interrupted by a server restart; queued again without using an attempt"
        ),
        Event::Retired => "an event this version no longer reads".to_string(),
        Event::Stalled { token, reason } => format!("{token} stalled: {reason}; queued again"),
        Event::ResetFailed {
            spec,
            platform,
            reason,
        } => format!("{spec} on {platform}: reset failed ({reason}); filed BLOCKED"),
        Event::Triaged {
            problem, reason, ..
        } => format!("problem {problem} triaged ({reason})"),
        Event::EvidenceAdded {
            problem,
            file,
            reason,
        } => format!("problem {problem} shows {file} ({reason})"),
        Event::InstallStarted { platform } => {
            format!("installing a build on {platform} with the install hook")
        }
        Event::InstallFailed { platform, reason } => {
            format!("install failed on {platform}: {reason}")
        }
        Event::BuildInstalled {
            platform,
            build,
            reruns,
        } => format!(
            "build {} installed on {platform}: {} spec(s) to rerun",
            build.label(),
            reruns.len()
        ),
        Event::PlatformsAdded { platforms } => format!(
            "added {}: their specs join the run, which is open again",
            platforms
                .iter()
                .map(Platform::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Event::SpecsAdded { specs } => format!(
            "added {}: their rows join the run, not run yet",
            specs.join(", ")
        ),
        Event::Requeued { rows, reason, .. } => format!(
            "queued again: {} ({reason})",
            rows.iter()
                .map(|r| format!("{} on {}", r.spec, r.platform))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Event::SpecChanged { spec } => {
            format!("{spec} changed since the run started: reread from disk")
        }
        Event::Paused { reason } => format!("paused: {reason}"),
        Event::Relabelled { label, reason } => format!("relabelled \"{label}\": {reason}"),
        Event::Resumed => "resumed".into(),
        Event::Finished { result_counts: c } => format!(
            "finished: {} PASS, {} FAIL, {} BLOCKED, {} not run",
            c.pass, c.fail, c.blocked, c.not_run
        ),
        Event::Usage {
            token,
            calls,
            duration_ms,
            ..
        } => format!(
            "{token} used {} calls in {}s",
            calls.values().sum::<u32>(),
            duration_ms / 1000
        ),
        Event::Tokens { token, tokens, .. } => format!("{token} used {tokens} tokens"),
        Event::Reviewer {
            spec,
            platform,
            unsettled: Some(why),
            ..
        } => format!("review unsettled: {spec} on {platform} needs your review ({why})"),
        Event::Reviewer { spec, platform, .. } => {
            format!("a reviewer of {spec} on {platform} ended")
        }
    };
    format!("#{} {what}", entry.seq)
}
