use crate::ui::app::Tty7App;
use crate::ui::dialog::{self, Tone};
use crate::ui::host_ops::{HostOps, SharedHost};
use crate::ui::i18n::{L10nKey, t};
use gpui::{AnyElement, Context, Entity, Window, div, prelude::*, px};
use gpui_component::{
    ActiveTheme as _, WindowExt as _,
    input::{Input, InputState},
};
use std::path::PathBuf;

type Launch = Box<dyn FnOnce(&mut Tty7App, &mut Window, &mut Context<Tty7App>)>;

pub(super) struct RelayPreview {
    pub host: SharedHost,
    pub path: PathBuf,
    pub summary: String,
    pub handoff: Option<u64>,
    pub launch: Launch,
    pub input: Entity<InputState>,
}

pub(super) fn preview_input(
    markdown: String,
    window: &mut Window,
    cx: &mut Context<Tty7App>,
) -> Entity<InputState> {
    cx.new(|cx| {
        InputState::new(window, cx)
            .multi_line(true)
            .soft_wrap(true)
            .default_value(markdown)
    })
}

impl Tty7App {
    pub(super) fn show_relay_preview(
        &mut self,
        preview: RelayPreview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.relay_preview.is_some() {
            if preview.handoff.is_some() {
                self.cancel_pending_handoff(cx);
            }
            window.push_notification(t(L10nKey::RelayPreviewBusy), cx);
            return;
        }
        preview
            .input
            .update(cx, |state, cx| state.focus(window, cx));
        self.relay_preview = Some(preview);
        cx.notify();
    }

    fn cancel_relay_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .relay_preview
            .take()
            .is_some_and(|p| p.handoff.is_some())
        {
            self.cancel_pending_handoff(cx);
        }
        self.focus_active(window, cx);
        cx.notify();
    }

    fn confirm_relay_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(preview) = self.relay_preview.as_ref() else {
            return;
        };
        let markdown = preview.input.read(cx).value().to_string();
        if markdown.trim().is_empty() {
            window.push_notification(t(L10nKey::RelayPreviewEmpty), cx);
            return;
        }
        let preview = self.relay_preview.take().unwrap();
        self.focus_active(window, cx);
        cx.notify();
        self.write_relay(preview, markdown, window, cx);
    }

    pub(super) fn write_relay(
        &mut self,
        preview: RelayPreview,
        markdown: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path = preview.path.clone();
        HostOps::run_in(
            preview.host.clone(),
            window,
            cx,
            move |h| {
                if let Some(parent) = path.parent() {
                    h.create_dir(parent, true)?;
                }
                h.write_file(&path, markdown.as_bytes())
            },
            move |app, result, window, cx| {
                if let Some(id) = preview.handoff {
                    let Some(p) = app.pending_handoff.as_mut().filter(|p| p.id == id) else {
                        return;
                    };
                    p.completing = result.is_err();
                }
                if let Err(err) = result {
                    log::warn!("relay document write failed: {err}");
                    window.push_notification(t(L10nKey::RelayUnavailable), cx);
                    app.show_relay_preview(preview, window, cx);
                    return;
                }
                (preview.launch)(app, window, cx);
            },
        );
    }

    pub(super) fn render_relay_preview(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let preview = self.relay_preview.as_ref()?;
        let title = t(L10nKey::RelayPreviewTitle);
        let confirm = if preview.handoff.is_some() {
            L10nKey::HandoffDialogConfirm
        } else {
            L10nKey::ReviewDialogConfirm
        };
        let rungs = dialog::popover_rungs(cx);
        let card = dialog::card("relay-preview", title, 780., cx)
            .max_w(gpui::relative(0.94))
            .h(gpui::relative(0.75))
            .max_h(gpui::relative(0.85))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(dialog::header(title, cx))
            .child(
                dialog::body()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(12.))
                            .text_color(cx.theme().muted_foreground)
                            .child(preview.summary.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .debug_selector(|| "relay-preview-editor".into())
                            .child(
                                Input::new(&preview.input)
                                    .h_full()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(cx.theme().mono_font_size),
                            ),
                    ),
            )
            .child(
                dialog::footer(cx)
                    .child(
                        dialog::button(
                            "relay-preview-cancel",
                            t(L10nKey::Cancel),
                            Tone::Secondary,
                            true,
                            rungs,
                            cx,
                            cx.listener(|this, _, window, cx| {
                                this.cancel_relay_preview(window, cx)
                            }),
                        )
                        .debug_selector(|| "relay-preview-cancel".into()),
                    )
                    .child(
                        dialog::button(
                            "relay-preview-confirm",
                            t(confirm),
                            Tone::Primary,
                            true,
                            rungs,
                            cx,
                            cx.listener(|this, _, window, cx| {
                                this.confirm_relay_preview(window, cx)
                            }),
                        )
                        .debug_selector(|| "relay-preview-confirm".into()),
                    ),
            );
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .bg(crate::ui::presets::scrim_fill(cx))
                .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, window, cx| {
                    if ev.keystroke.key == "escape" {
                        cx.stop_propagation();
                        this.cancel_relay_preview(window, cx);
                    }
                }))
                .flex()
                .items_center()
                .justify_center()
                .child(card)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::app::test_window::harness_with_tabs;
    use std::{
        cell::Cell,
        rc::Rc,
        time::{Duration, Instant},
    };

    #[gpui::test]
    fn failed_write_returns_to_edited_preview_without_launch(cx: &mut gpui::TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 1);
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("file");
        std::fs::write(&parent, "keep").unwrap();
        app.update_in(&mut vcx, |app, window, cx| {
            let input = preview_input("edited".into(), window, cx);
            let draft = RelayPreview {
                host: tty7_core::host::local::LocalHost::new(),
                path: parent.join("doc.md"),
                summary: "Test".into(),
                handoff: None,
                launch: Box::new(|_, _, _| panic!("launch after failed write")),
                input,
            };
            app.show_relay_preview(draft, window, cx);
            app.confirm_relay_preview(window, cx);
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            vcx.run_until_parked();
            if app.update(&mut vcx, |app, cx| {
                app.relay_preview
                    .as_ref()
                    .is_some_and(|p| p.input.read(cx).value().as_str() == "edited")
            }) {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!("failed write lost the draft");
    }

    #[gpui::test]
    fn preview_only_writes_confirmed_edits_before_launch(cx: &mut gpui::TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 1);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preview.md");
        let launched = Rc::new(Cell::new(false));
        for action in ["relay-preview-cancel", "relay-preview-confirm"] {
            app.update_in(&mut vcx, |app, window, cx| {
                let input = preview_input("original".into(), window, cx);
                let launched = launched.clone();
                let path = path.clone();
                let draft = RelayPreview {
                    host: tty7_core::host::local::LocalHost::new(),
                    path: path.clone(),
                    summary: "Test".into(),
                    handoff: None,
                    launch: Box::new(move |_, _, _| {
                        assert_eq!(std::fs::read_to_string(path).unwrap(), "edited");
                        launched.set(true);
                    }),
                    input: input.clone(),
                };
                app.show_relay_preview(draft, window, cx);
                input.update(cx, |s, cx| s.set_value("edited", window, cx));
            });
            vcx.run_until_parked();
            assert!(!path.exists());
            let button = vcx.debug_bounds(action).unwrap();
            vcx.simulate_click(button.center(), gpui::Modifiers::none());
            vcx.run_until_parked();
            assert!(vcx.debug_bounds(action).is_none());
            if action == "relay-preview-cancel" {
                assert!(!launched.get());
                assert!(!path.exists());
            }
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while !launched.get() && Instant::now() < deadline {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(launched.get());
    }

    #[gpui::test]
    fn preview_editor_fills_dialog_height_beyond_single_line(cx: &mut gpui::TestAppContext) {
        let (app, mut vcx, _streams) = harness_with_tabs(cx, 1);
        let markdown = (1..=40)
            .map(|i| format!("line {i}: context preview body"))
            .collect::<Vec<_>>()
            .join("\n");
        let viewport = app.update_in(&mut vcx, |app, window, cx| {
            let input = preview_input(markdown, window, cx);
            let draft = RelayPreview {
                host: tty7_core::host::local::LocalHost::new(),
                path: PathBuf::from("/tmp/relay-preview-layout-test.md"),
                summary: "Test summary".into(),
                handoff: None,
                launch: Box::new(|_, _, _| {}),
                input,
            };
            app.show_relay_preview(draft, window, cx);
            window.viewport_size()
        });
        vcx.run_until_parked();

        let editor = vcx
            .debug_bounds("relay-preview-editor")
            .expect("relay-preview-editor bounds");
        let confirm = vcx
            .debug_bounds("relay-preview-confirm")
            .expect("relay-preview-confirm bounds");

        assert!(
            editor.size.height > px(200.),
            "expected multi-line editor height > 200px, got {:?}",
            editor.size.height
        );
        assert!(
            editor.size.height < viewport.height,
            "expected editor height {:?} < viewport height {:?}",
            editor.size.height,
            viewport.height
        );
        assert!(
            editor.bottom() <= confirm.top(),
            "expected editor bottom {:?} <= confirm top {:?}",
            editor.bottom(),
            confirm.top()
        );
        assert!(
            confirm.bottom() <= viewport.height,
            "expected confirm bottom {:?} <= viewport height {:?}",
            confirm.bottom(),
            viewport.height
        );
    }
}
