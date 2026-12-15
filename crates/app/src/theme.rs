//! 全局主题和原生窗口材质。透明度只用于背景层，文本和图表使用主题前景色。

use crate::preferences::{Appearance, ClientPreferences};
use gpui_kit::component::{ActiveTheme, Theme, ThemeMode};
use gpui_kit::*;

struct Palette {
    background: u32,
    ink: u32,
    muted_ink: u32,
    accent: u32,
    on_accent: u32,
    flyout: u32,
    success: u32,
    danger: u32,
    on_danger: u32,
    metrics: [u32; 3],
}

const DARK: Palette = Palette {
    background: 0x191919,
    ink: 0xffffff,
    muted_ink: 0xc5c5c5,
    accent: 0x60cdff,
    on_accent: 0x000000,
    flyout: 0x2c2c2c,
    success: 0x6ccb5f,
    danger: 0xff99a4,
    on_danger: 0x000000,
    metrics: [0x5cc2ed, 0xb494f3, 0x6cd9c7],
};

const LIGHT: Palette = Palette {
    background: 0xeff3f9,
    ink: 0x182438,
    muted_ink: 0x52647c,
    accent: 0x215bc8,
    on_accent: 0xffffff,
    flyout: 0xffffff,
    success: 0x167746,
    danger: 0xb82621,
    on_danger: 0xffffff,
    metrics: [0x2463d4, 0x007f72, 0x8246ce],
};

pub(crate) fn install_window_surface(cx: &mut App) {
    gpui_kit::base::Root::register_plugin(cx, |_, _| WindowSurface);
}

struct WindowSurface;

impl Render for WindowSurface {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

impl gpui_kit::base::RootPlugin for WindowSurface {
    fn style(&self, surface: &mut Stateful<Div>, _: &mut Window, cx: &mut App) {
        // GPUI Kit 默认在页面下面铺一层不透明底色；在根表面替换它才能露出磨砂。
        surface
            .style()
            .refine(&StyleRefinement::default().bg(window_tint(cx)));
    }
}

/// 新窗口与系统深浅模式同步，打开后也响应系统外观变化。
pub(crate) fn bind_window(window: &mut Window, cx: &mut App) {
    #[cfg(target_os = "windows")]
    apply_desktop_backdrop(window, window_background(cx));
    apply_window_theme(window, cx);
    window
        .observe_window_appearance(apply_window_theme)
        .detach();
}

pub(crate) fn apply_window_theme(window: &mut Window, cx: &mut App) {
    let mode = match ClientPreferences::get(cx).appearance {
        Appearance::System => ThemeMode::from(window.appearance()),
        Appearance::Light => ThemeMode::Light,
        Appearance::Dark => ThemeMode::Dark,
    };
    apply(mode, cx);
}

pub(crate) fn apply_window_material(window: &Window, cx: &mut App) {
    let appearance = window_background(cx);
    window.set_background_appearance(appearance);
    #[cfg(target_os = "windows")]
    apply_desktop_backdrop(window, appearance);
    cx.refresh_windows();
}

fn apply(mode: ThemeMode, cx: &mut App) {
    if cx.theme().mode != mode {
        Theme::change(mode, None, cx);
    }

    let dark = mode.is_dark();
    let palette = if dark { DARK } else { LIGHT };
    let color = |value| Hsla::from(rgb(value));
    let contrast = if dark { white() } else { black() };
    let transparent = Hsla::transparent_black();
    let ink = color(palette.ink);
    let accent = color(palette.accent);
    let layer = if dark {
        color(0x202020)
    } else {
        white().opacity(0.88)
    };
    let hover = contrast.opacity(if dark { 0.06 } else { 0.055 });
    let pressed = contrast.opacity(if dark { 0.04 } else { 0.085 });
    let stroke = if dark {
        color(0x2d2d2d)
    } else {
        ink.opacity(0.115)
    };

    Theme::update(cx, |theme| {
        theme.notification.placement = Anchor::BottomRight;
        theme.notification.max_items = 4;
        theme.notification.width = px(344.);
        theme.radius = px(if dark { 4. } else { 6. });
        theme.shadow = !dark;
        let colors = &mut theme.colors;
        colors.background = color(palette.background);
        colors.foreground = ink;
        colors.muted_foreground = color(palette.muted_ink);
        colors.muted = contrast.opacity(if dark { 0.057 } else { 0.045 });
        colors.group_box = layer;
        colors.group_box_foreground = ink;
        colors.border = stroke;
        colors.input = ink.opacity(if dark { 0.105 } else { 0.20 });
        colors.ring = accent;
        colors.primary = accent;
        colors.primary_foreground = color(palette.on_accent);
        colors.primary_hover = accent.blend(black().opacity(0.10));
        colors.primary_active = accent.blend(black().opacity(0.18));
        // Kit 1.0 的实心按钮单独使用 button_* 色值。
        colors.button_primary = accent;
        colors.button_primary_foreground = colors.primary_foreground;
        colors.button_primary_hover = colors.primary_hover;
        colors.button_primary_active = colors.primary_active;
        colors.secondary = white().opacity(if dark { 0.064 } else { 0.67 });
        colors.secondary_foreground = ink;
        colors.secondary_hover = colors.secondary.blend(hover);
        colors.secondary_active = colors.secondary.blend(pressed);
        colors.accent = hover;
        colors.accent_foreground = ink;
        colors.popover = color(palette.flyout).opacity(0.97);
        colors.popover_foreground = ink;
        colors.title_bar = if dark { color(0x1e2023) } else { transparent };
        colors.title_bar_border = stroke;
        colors.selection = accent.opacity(0.22);
        colors.list = transparent;
        colors.list_even = transparent;
        colors.list_head = layer;
        colors.list_hover = hover;
        colors.list_active = if dark {
            white().opacity(0.08)
        } else {
            accent.opacity(0.14)
        };
        colors.list_active_border = accent.opacity(0.35);
        colors.scrollbar = transparent;
        colors.scrollbar_thumb = contrast.opacity(0.20);
        colors.scrollbar_thumb_hover = contrast.opacity(0.35);
        colors.link = accent;
        colors.link_hover = colors.primary_hover;
        colors.link_active = colors.primary_active;
        colors.success = color(palette.success);
        colors.success_foreground = color(if dark { 0x09261a } else { 0xffffff });
        colors.success_hover = colors.success.blend(contrast.opacity(0.10));
        colors.success_active = colors.success.blend(contrast.opacity(0.18));
        colors.danger = color(palette.danger);
        colors.danger_foreground = color(palette.on_danger);
        colors.danger_hover = colors.danger.blend(contrast.opacity(0.10));
        colors.danger_active = colors.danger.blend(contrast.opacity(0.18));
        colors.button_danger = colors.danger;
        colors.button_danger_foreground = colors.danger_foreground;
        colors.button_danger_hover = colors.danger_hover;
        colors.button_danger_active = colors.danger_active;
        [colors.chart_1, colors.chart_2, colors.chart_3] = palette.metrics.map(color);
        colors.chart_grid = if dark { stroke } else { ink.opacity(0.105) };
    });
}

/// 底色着色后仍能露出原生材质；纯色窗口直接使用主题底色。
fn window_tint(cx: &App) -> Hsla {
    let theme = cx.theme();
    let opaque = window_background(cx) == WindowBackgroundAppearance::Opaque;
    if theme.is_dark() {
        // 磨砂只透过标题栏和导航栏，内容区使用固定的深灰底色。
        theme.title_bar.opacity(if opaque { 1. } else { 0.91 })
    } else {
        theme.background.opacity(if opaque { 1. } else { 0.87 })
    }
}

pub(crate) fn window_background(cx: &App) -> WindowBackgroundAppearance {
    if ClientPreferences::get(cx).frosted {
        native_background()
    } else {
        WindowBackgroundAppearance::Opaque
    }
}

pub(crate) fn supports_frosted() -> bool {
    native_background() != WindowBackgroundAppearance::Opaque
}

#[cfg(target_os = "windows")]
fn native_background() -> WindowBackgroundAppearance {
    use std::{mem::size_of, sync::OnceLock};
    use windows_sys::{
        Wdk::System::SystemServices::RtlGetVersion,
        Win32::System::SystemInformation::OSVERSIONINFOW,
    };

    static MATERIAL: OnceLock<WindowBackgroundAppearance> = OnceLock::new();
    *MATERIAL.get_or_init(|| {
        if std::env::var("GPUI_DISABLE_DIRECT_COMPOSITION")
            .is_ok_and(|value| value == "1" || value == "true")
        {
            return WindowBackgroundAppearance::Opaque;
        }

        let mut version = OSVERSIONINFOW {
            dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
            ..Default::default()
        };
        // RtlGetVersion 写入按 dwOSVersionInfoSize 初始化的结构。
        if unsafe { RtlGetVersion(&mut version) } < 0 {
            return WindowBackgroundAppearance::Opaque;
        }
        match version.dwBuildNumber {
            // 用 GPUI 的系统背景模式创建透明表面，开窗时切换为 DWM 亚克力。
            22621.. => WindowBackgroundAppearance::MicaBackdrop,
            17763.. => WindowBackgroundAppearance::Blurred,
            _ => WindowBackgroundAppearance::Opaque,
        }
    })
}

#[cfg(target_os = "windows")]
fn apply_desktop_backdrop(window: &Window, appearance: WindowBackgroundAppearance) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::{
        Graphics::Dwm::{
            DWMSBT_NONE, DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE,
            DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
        },
        UI::Controls::MARGINS,
    };

    if native_background() != WindowBackgroundAppearance::MicaBackdrop {
        return;
    }
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return;
    };
    let hwnd = handle.hwnd.get() as *mut _;
    let acrylic = appearance == WindowBackgroundAppearance::MicaBackdrop;
    let material = if acrylic {
        DWMSBT_TRANSIENTWINDOW
    } else {
        DWMSBT_NONE
    };
    let margin = if acrylic { -1 } else { 0 };
    let margins = MARGINS {
        cxLeftWidth: margin,
        cxRightWidth: margin,
        cyTopHeight: margin,
        cyBottomHeight: margin,
    };
    // HWND 来自仍存活的 GPUI 窗口，传入的材质和边距只在调用期间读取。
    unsafe {
        let result = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE as u32,
            std::ptr::from_ref(&material).cast(),
            std::mem::size_of_val(&material) as u32,
        );
        if result < 0 {
            tracing::debug!(hresult = %format_args!("{result:#x}"), "无法设置 DWM 窗口材质");
            if acrylic {
                window.set_background_appearance(WindowBackgroundAppearance::Blurred);
            }
        } else {
            let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
        }
    }
}

#[cfg(target_os = "macos")]
fn native_background() -> WindowBackgroundAppearance {
    WindowBackgroundAppearance::Blurred
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn native_background() -> WindowBackgroundAppearance {
    WindowBackgroundAppearance::Opaque
}
