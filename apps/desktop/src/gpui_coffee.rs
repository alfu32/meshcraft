//! "Buy Me a Coffee" title-bar button and its QR-code popup (issue #33).
use super::*;
use gpui_component::link::Link;

/// Donation page opened by the popup link; the application never contacts it itself.
pub(super) const PAGE_URL: &str = "https://buymeacoffee.com/alfu32";

/// Windows narrower than this show only the cup, so the title bar keeps its window controls.
const COMPACT_BELOW: f32 = 1280.;

/// Narrowest window whose title bar fits the tool buttons, a usable search box, the compact
/// Buy Me a Coffee button and the window controls (about 934 px).
pub(super) const MIN_WINDOW_WIDTH: f32 = 960.;

pub(super) fn compact(window_width: f32) -> bool {
    window_width < COMPACT_BELOW
}

/// Always-visible button placed right before the window controls.
pub(super) fn button(
    shell: &MeshcraftShell,
    window: &Window,
    cx: &mut Context<MeshcraftShell>,
) -> gpui::AnyElement {
    let compact = compact(f32::from(window.viewport_size().width));
    let open = shell.session.native_coffee_open();
    div()
        .id("coffee/button")
        .relative()
        .flex()
        .flex_shrink_0()
        .items_center()
        .h(px(24.))
        .px(px(if compact { 5. } else { 10. }))
        .mx(px(if compact { 3. } else { 8. }))
        .rounded(px(6.))
        .bg(rgb(if open { 0xffeb66 } else { 0xffdd00 }))
        .text_color(rgb(0x1b1b1b))
        .text_xs()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .cursor_pointer()
        .hover(|style| style.bg(rgb(0xffe94d)))
        .on_mouse_down(gpui::MouseButton::Left, |_, window, cx| {
            // The title bar starts a window drag on mouse down; the button must not.
            window.prevent_default();
            cx.stop_propagation();
        })
        .on_click(cx.listener(|shell, _, _, cx| {
            shell.dispatch("help.buy_me_a_coffee");
            cx.notify();
        }))
        .child(if compact {
            "☕"
        } else {
            "☕ Buy Me a Coffee"
        })
        .child(super::workspace_controls::bounds_probe(
            shell,
            "coffee/button".to_owned(),
        ))
        .into_any_element()
}

/// Modal popup with the QR code, the clickable page link and a close button.
pub(super) fn overlay(
    shell: &MeshcraftShell,
    cx: &mut Context<MeshcraftShell>,
) -> Option<gpui::AnyElement> {
    if !shell.session.native_coffee_open() {
        return None;
    }
    let dialog = div()
        .w(px(380.))
        .p(px(18.))
        .rounded(px(8.))
        .bg(rgb(0x202832))
        .border_1()
        .border_color(rgb(0x536477))
        .shadow_lg()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(12.))
        .child(div().text_lg().child("☕ Buy Me a Coffee"))
        .child(
            div()
                .text_sm()
                .text_color(rgb(0xa4b2c1))
                .child("Meshcraft is free. Scan the code to support its development."),
        )
        .child(
            div()
                .relative()
                .p(px(8.))
                .rounded(px(6.))
                .bg(rgb(0xffffff))
                .child(img("branding/buymeacoffee-qr.png").size(px(300.)))
                .child(super::workspace_controls::bounds_probe(
                    shell,
                    "coffee/qr".to_owned(),
                )),
        )
        .child(
            div()
                .relative()
                .child(
                    Link::new("coffee/link")
                        .href(PAGE_URL)
                        .child(PAGE_URL.trim_start_matches("https://")),
                )
                .child(super::workspace_controls::bounds_probe(
                    shell,
                    "coffee/link".to_owned(),
                )),
        )
        .child(
            div()
                .relative()
                .child(
                    Button::new("coffee/close")
                        .label("Close")
                        .on_click(cx.listener(|shell, _, _, cx| {
                            shell.session.native_set_coffee_open(false);
                            cx.notify();
                        })),
                )
                .child(super::workspace_controls::bounds_probe(
                    shell,
                    "coffee/close".to_owned(),
                )),
        );
    Some(
        div()
            .id("coffee/overlay")
            .absolute()
            .inset_0()
            .occlude()
            .bg(gpui::rgba(0x00000088))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|shell, _, _, cx| {
                    // A click on the backdrop dismisses the popup.
                    shell.session.native_set_coffee_open(false);
                    cx.notify();
                }),
            )
            .on_mouse_down(gpui::MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(dialog),
            )
            .into_any_element(),
    )
}
