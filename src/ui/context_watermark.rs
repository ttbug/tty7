//! Context window high-watermark state machine and top reminder banner.

use std::collections::HashMap;
use std::hash::Hash;

use gpui::{AnyElement, Context, Entity, EntityId, Window, div, prelude::*, px};
use gpui_component::{ActiveTheme as _, h_flex};

use crate::core::cli_agent::CLIAgent;
use crate::terminal::view::TerminalView;
use crate::ui::app::Tty7App;
use crate::ui::i18n::{L10nKey, t, t_fmt};

pub(crate) const CONTEXT_WARN_PERCENT: u8 = 80;
pub(crate) const CONTEXT_CRITICAL_PERCENT: u8 = 95;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum WatermarkTier {
    High,
    Critical,
}

impl WatermarkTier {
    pub(crate) fn from_percent(percent: u8) -> Option<Self> {
        if percent >= CONTEXT_CRITICAL_PERCENT {
            Some(Self::Critical)
        } else if percent >= CONTEXT_WARN_PERCENT {
            Some(Self::High)
        } else {
            None
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DismissedWatermark {
    session_id: Option<String>,
    tier: WatermarkTier,
}

/// Tracks per-pane dismissal of high-watermark reminders.
///
/// Dismissing at 80% suppresses the first reminder for the same session until
/// usage crosses 95%, drops back below 80% (e.g. `/compact` or `/clear`), or
/// switches to another `session_id`.
#[derive(Clone, Debug)]
pub(crate) struct ContextWatermarkTracker<K: Eq + Hash> {
    dismissed: HashMap<K, DismissedWatermark>,
}

impl<K: Eq + Hash> Default for ContextWatermarkTracker<K> {
    fn default() -> Self {
        Self {
            dismissed: HashMap::new(),
        }
    }
}

impl<K: Eq + Hash> ContextWatermarkTracker<K> {
    pub(crate) fn sync_usage(&mut self, key: K, session_id: Option<&str>, percent: Option<u8>) {
        if percent.is_none_or(|pct| pct < CONTEXT_WARN_PERCENT) {
            self.dismissed.remove(&key);
            return;
        }
        let session_changed = self
            .dismissed
            .get(&key)
            .is_some_and(|entry| entry.session_id.as_deref() != session_id);
        if session_changed {
            self.dismissed.remove(&key);
        }
    }

    pub(crate) fn dismiss(&mut self, key: K, session_id: Option<String>, tier: WatermarkTier) {
        match self.dismissed.get_mut(&key) {
            Some(entry) if entry.session_id == session_id => {
                if tier > entry.tier {
                    entry.tier = tier;
                }
            }
            _ => {
                self.dismissed
                    .insert(key, DismissedWatermark { session_id, tier });
            }
        }
    }

    pub(crate) fn remove(&mut self, key: &K) {
        self.dismissed.remove(key);
    }

    pub(crate) fn active_tier(
        &self,
        key: &K,
        session_id: Option<&str>,
        percent: u8,
    ) -> Option<WatermarkTier> {
        let raw = WatermarkTier::from_percent(percent)?;
        let Some(entry) = self.dismissed.get(key) else {
            return Some(raw);
        };
        if entry.session_id.as_deref() != session_id {
            return Some(raw);
        }
        (raw > entry.tier).then_some(raw)
    }
}

pub(crate) fn is_watermark_supported(agent: CLIAgent) -> bool {
    matches!(agent, CLIAgent::Codex | CLIAgent::Claude)
}

pub(crate) fn format_token_count(tokens: u64) -> String {
    if tokens < 1_000 {
        return tokens.to_string();
    }
    if tokens < 999_500 {
        let k = (tokens + 500) / 1_000;
        return format!("{k}k");
    }
    let tenths = (tokens + 50_000) / 100_000;
    let whole = tenths / 10;
    let frac = tenths % 10;
    if frac == 0 {
        format!("{whole}M")
    } else {
        format!("{whole}.{frac}M")
    }
}

impl Tty7App {
    pub(crate) fn on_agent_context_usage_changed(
        &mut self,
        view: &Entity<TerminalView>,
        cx: &mut Context<Self>,
    ) {
        let session = view.read(cx).agent_session();
        let session_id = session.as_ref().and_then(|s| s.session_id.as_deref());
        let percent = session
            .as_ref()
            .and_then(|s| s.readout.context_usage_percent());
        self.context_watermarks
            .sync_usage(view.entity_id(), session_id, percent);
        cx.notify();
    }

    pub(crate) fn dismiss_context_watermark(
        &mut self,
        pane_id: EntityId,
        session_id: Option<String>,
        tier: WatermarkTier,
        cx: &mut Context<Self>,
    ) {
        self.context_watermarks.dismiss(pane_id, session_id, tier);
        cx.notify();
    }

    pub(crate) fn render_context_watermark_banner(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let active_index = self.active;
        let tab = self.tabs.get(active_index)?;
        if tab.is_asleep() {
            return None;
        }
        let active_tab_id = tab.tree_id.get();
        if self
            .pending_handoff
            .as_ref()
            .is_some_and(|p| p.source_tab_id == active_tab_id)
            || self
                .handoff_node_for_tab(active_tab_id)
                .is_some_and(|node| node.handed_off)
        {
            return None;
        }

        let pane = tab.pane.focused_or_first(window, cx)?;
        let view = pane.read(cx);
        let agent = view.agent()?;
        if !is_watermark_supported(agent) {
            return None;
        }
        let session = view.agent_session()?;
        let used = session.readout.context_used_tokens?;
        let limit = session.readout.context_window_tokens.filter(|&w| w > 0)?;
        let pct = session.readout.context_usage_percent()?;
        let session_id = session.session_id;
        let pane_entity_id = pane.entity_id();
        let tier =
            self.context_watermarks
                .active_tier(&pane_entity_id, session_id.as_deref(), pct)?;

        let danger = cx.theme().danger;
        let (bg_alpha, border_alpha) = match tier {
            WatermarkTier::High => (0.11, 0.32),
            WatermarkTier::Critical => (0.16, 0.45),
        };
        let message = t_fmt(
            L10nKey::ContextWatermarkMessage,
            &[
                ("pct", &pct.to_string()),
                ("used", &format_token_count(used)),
                ("limit", &format_token_count(limit)),
            ],
        );

        let bar = h_flex()
            .id("context-watermark-banner")
            .debug_selector(|| "context-watermark-banner".into())
            .w_full()
            .h(px(34.))
            .flex_shrink_0()
            .px(px(12.))
            .items_center()
            .justify_between()
            .gap(px(10.))
            .bg(danger.opacity(bg_alpha))
            .border_b(crate::ui::theme::hairline(window))
            .border_color(danger.opacity(border_alpha))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .px(px(8.))
                            .h(px(22.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(danger.opacity(0.55))
                            .bg(danger.opacity(0.18))
                            .text_size(px(11.5))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(danger)
                            .child(t(L10nKey::ContextWatermarkBadge)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.))
                            .text_color(cx.theme().foreground)
                            .child(message),
                    ),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        h_flex()
                            .id("context-watermark-handoff")
                            .debug_selector(|| "context-watermark-handoff".into())
                            .items_center()
                            .px(px(10.))
                            .h(px(24.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(danger.opacity(0.60))
                            .bg(danger.opacity(0.20))
                            .text_size(px(11.5))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(cx.theme().foreground)
                            .cursor_pointer()
                            .hover(|s| s.bg(danger.opacity(0.30)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_handoff_prompt(active_index, pane.clone(), window, cx);
                            }))
                            .child(t(L10nKey::ContextWatermarkHandoff)),
                    )
                    .child(
                        h_flex()
                            .id("context-watermark-dismiss")
                            .debug_selector(|| "context-watermark-dismiss".into())
                            .items_center()
                            .px(px(6.))
                            .h(px(24.))
                            .rounded(px(5.))
                            .text_size(px(11.5))
                            .text_color(cx.theme().muted_foreground)
                            .cursor_pointer()
                            .hover(|s| s.text_color(cx.theme().foreground))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.dismiss_context_watermark(
                                    pane_entity_id,
                                    session_id.clone(),
                                    tier,
                                    cx,
                                );
                            }))
                            .child(t(L10nKey::ContextWatermarkDismiss)),
                    ),
            );

        Some(bar.into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watermark_state_machine_handles_dismiss_95_retrigger_and_reset() {
        let mut tracker = ContextWatermarkTracker::default();
        let pane = 1u64;

        // Below 80%: never active.
        assert_eq!(tracker.active_tier(&pane, Some("s1"), 79), None);

        // Reaches 80%: High tier triggers.
        assert_eq!(
            tracker.active_tier(&pane, Some("s1"), 81),
            Some(WatermarkTier::High)
        );

        // Dismiss at 81%: suppresses High (80..94) for the same session.
        tracker.dismiss(pane, Some("s1".into()), WatermarkTier::High);
        assert_eq!(tracker.active_tier(&pane, Some("s1"), 81), None);
        assert_eq!(tracker.active_tier(&pane, Some("s1"), 94), None);

        // Crossing 95% re-triggers once as Critical.
        assert_eq!(
            tracker.active_tier(&pane, Some("s1"), 95),
            Some(WatermarkTier::Critical)
        );

        // Dismissing at 95% keeps the session silent even at 100%.
        tracker.dismiss(pane, Some("s1".into()), WatermarkTier::Critical);
        assert_eq!(tracker.active_tier(&pane, Some("s1"), 95), None);
        assert_eq!(tracker.active_tier(&pane, Some("s1"), 100), None);

        // Switching session_id on the same pane clears prior dismissal.
        assert_eq!(
            tracker.active_tier(&pane, Some("s2"), 82),
            Some(WatermarkTier::High)
        );
        tracker.sync_usage(pane, Some("s2"), Some(82));
        assert_eq!(
            tracker.active_tier(&pane, Some("s2"), 82),
            Some(WatermarkTier::High)
        );

        // Dismissing s2 then compacting below 80% resets dismissal so >=80% warns again later.
        tracker.dismiss(pane, Some("s2".into()), WatermarkTier::Critical);
        assert_eq!(tracker.active_tier(&pane, Some("s2"), 98), None);
        tracker.sync_usage(pane, Some("s2"), Some(40));
        assert_eq!(
            tracker.active_tier(&pane, Some("s2"), 80),
            Some(WatermarkTier::High)
        );
    }

    #[test]
    fn supported_agents_cover_only_codex_and_claude_in_phase_1() {
        assert!(is_watermark_supported(CLIAgent::Codex));
        assert!(is_watermark_supported(CLIAgent::Claude));
        assert!(!is_watermark_supported(CLIAgent::Antigravity));
        assert!(!is_watermark_supported(CLIAgent::OpenCode));
        assert!(!is_watermark_supported(CLIAgent::Gemini));
    }

    #[test]
    fn token_counts_format_compactly() {
        assert_eq!(format_token_count(0), "0");
        assert_eq!(format_token_count(999), "999");
        assert_eq!(format_token_count(1_000), "1k");
        assert_eq!(format_token_count(258_400), "258k");
        assert_eq!(format_token_count(385_000), "385k");
        assert_eq!(format_token_count(475_000), "475k");
        assert_eq!(format_token_count(999_500), "1M");
        assert_eq!(format_token_count(1_000_000), "1M");
        assert_eq!(format_token_count(1_260_000), "1.3M");
    }
}
