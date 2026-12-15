//! 应用外壳（根视图）：在登录页与会话页之间切换，并记住关闭前的界面。

use crate::notifications::Notices;
use crate::preferences::{ClientPreferences, StartPage};
use crate::theme;
use crate::ui::{ConnectionStatus, brand_mark, nav_variant};
use crate::views::{
    Dashboard, Login, Services,
    history_settings::{
        HistoryPreferences, HistorySettings, HistorySettingsChange, HistorySources,
    },
    settings::{Settings, SettingsSession},
};
use client::{
    Client,
    history::{HistoryCache, SavedHistory},
};
use gpui_kit::assets::IconName;
use gpui_kit::base::StyledExt;
use gpui_kit::component::{
    ActiveTheme, Icon, Sizable,
    animation::cubic_bezier,
    button::{Button, ButtonVariants},
    h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use std::time::Duration;
use tokio::runtime::Handle;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Dashboard,
    Services,
    Settings,
}

/// macOS 关窗后保留当前登录，重开时复用同一会话。退出登录会一起清除。
#[derive(Clone)]
struct LastScreen {
    client: Client,
    page: Page,
}

impl Global for LastScreen {}

impl LastScreen {
    fn remember(client: &Client, page: Page, cx: &mut App) {
        cx.set_global(Self {
            client: client.clone(),
            page,
        });
    }
}

/// 最近创建的主窗口视图，供 macOS 应用菜单在全局动作中找到界面。
#[cfg(target_os = "macos")]
#[derive(Clone)]
pub(crate) struct MainView(pub(crate) WeakEntity<RemoteHelper>);

#[cfg(target_os = "macos")]
impl Global for MainView {}

/// 应用根视图：未登录时渲染登录页，登录后渲染监控或服务页。
pub(crate) struct RemoteHelper {
    pub(crate) runtime: Handle,
    pub(crate) login: Login,
    pub(crate) notices: Notices,
    session: Option<Session>,
    settings: Entity<Settings>,
    login_settings: bool,
    slide: Option<PageSlide>,
    offline_choices: Option<Vec<SavedHistory>>,
    opening_offline: bool,
    session_epoch: u64,
}

#[derive(Clone, Copy)]
struct PageSlide {
    id: usize,
    travel: Point<Pixels>,
    whole_view: bool,
}

struct Session {
    address: String,
    page: Page,
    dashboard: Entity<Dashboard>,
    services: Option<Entity<Services>>,
    history_settings: Entity<HistorySettings>,
    preferences: HistoryPreferences,
    client: Option<Client>,
    sources: HistorySources,
    connection_status: Entity<ConnectionStatus>,
    nav_expanded: bool,
    navigation: Entity<SessionBar>,
    host_bar: Entity<SessionBar>,
}

struct SessionStart {
    address: String,
    page: Page,
    client: Option<Client>,
    offline: Option<(HistoryCache, Option<i64>)>,
    preferences: HistoryPreferences,
}

impl RemoteHelper {
    pub(crate) fn new(runtime: Handle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let login = Login::new(window, cx);
        let settings = cx.new(|cx| Settings::new(runtime.clone(), window, cx));
        let mut previous = ClientPreferences::get(cx);
        cx.observe_global_in::<ClientPreferences>(window, move |view, window, cx| {
            let current = ClientPreferences::get(cx);
            if current.appearance != previous.appearance {
                theme::apply_window_theme(window, cx);
            }
            if current.frosted != previous.frosted {
                theme::apply_window_material(window, cx);
            }
            if current.refresh_rate != previous.refresh_rate
                && let Some(session) = &view.session
            {
                session.dashboard.update(cx, |dashboard, cx| {
                    dashboard.apply_refresh_preference(
                        previous.refresh_rate,
                        current.refresh_rate,
                        cx,
                    );
                });
            }
            previous = current;
        })
        .detach();
        let mut this = Self {
            runtime,
            login,
            notices: Notices::new(window),
            session: None,
            settings,
            login_settings: false,
            slide: None,
            offline_choices: None,
            opening_offline: false,
            session_epoch: 0,
        };
        // 重开窗口时回到关闭前的界面，而不是从登录页重新开始。
        if let Some(remembered) = cx.try_global::<LastScreen>().cloned() {
            this.enter_session(remembered.client, remembered.page, window, cx);
        }
        #[cfg(target_os = "macos")]
        cx.set_global(MainView(cx.weak_entity()));
        this
    }

    pub(crate) fn open_session(
        &mut self,
        client: Client,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let page = match ClientPreferences::get(cx).start_page {
            StartPage::Monitor => Page::Dashboard,
            StartPage::Services => Page::Services,
        };
        self.enter_session(client, page, window, cx);
        self.start_slide(point(px(0.), px(18.)), true);
    }

    fn enter_session(
        &mut self,
        client: Client,
        page: Page,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let address = client.address().unwrap_or("模拟数据").to_owned();
        self.make_session(
            SessionStart {
                address,
                page,
                client: Some(client),
                offline: None,
                preferences: HistoryPreferences::default(),
            },
            window,
            cx,
        );
        let epoch = self.session_epoch;
        let task = self.runtime.spawn(HistoryPreferences::load());
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(preferences)) = task.await {
                let _ = this.update_in(cx, |view, window, cx| {
                    if view.session_epoch == epoch {
                        view.history_change(
                            HistorySettingsChange::Preferences(preferences),
                            window,
                            cx,
                        );
                    }
                });
            }
        })
        .detach();
    }

    fn make_session(&mut self, start: SessionStart, window: &mut Window, cx: &mut Context<Self>) {
        let SessionStart {
            address,
            page,
            client,
            offline,
            preferences,
        } = start;
        self.session_epoch = self.session_epoch.wrapping_add(1);
        let epoch = self.session_epoch;
        let root = cx.weak_entity();
        let sources = HistorySources {
            sync: client
                .as_ref()
                .and_then(|client| client.history_sync(preferences.cache)),
            offline,
        };
        let offline = sources.offline.is_some();
        let connection_status = cx.new(|_| {
            if offline {
                ConnectionStatus::Offline
            } else {
                ConnectionStatus::Connecting
            }
        });
        let dashboard = cx.new(|cx| {
            Dashboard::new(
                self.runtime.clone(),
                client.clone(),
                self.notices,
                connection_status.clone(),
                cx,
            )
        });
        dashboard.update(cx, |view, cx| {
            view.set_active(page == Page::Dashboard, cx);
            view.history_sources(
                self.runtime.clone(),
                sources.clone(),
                preferences,
                false,
                cx,
            );
        });
        let services = client.as_ref().map(|client| {
            LastScreen::remember(client, page, cx);
            let services =
                cx.new(|_| Services::new(self.runtime.clone(), client.clone(), self.notices));
            if page == Page::Services {
                services.update(cx, |view, cx| view.refresh(window, cx));
            }
            services
        });
        let public_key = client
            .as_ref()
            .and_then(Client::public_key)
            .unwrap_or_default()
            .to_owned();
        let history_settings = cx.new(|cx| {
            HistorySettings::new(
                self.runtime.clone(),
                public_key,
                sources.clone(),
                preferences,
                move |change, window, cx| {
                    let _ = root.update(cx, |view, cx| {
                        if view.session_epoch == epoch {
                            view.history_change(change, window, cx);
                        }
                    });
                },
                window,
                cx,
            )
        });
        self.offline_choices = None;
        self.login_settings = false;
        self.settings.update(cx, |view, cx| {
            view.set_session(
                Some(SettingsSession {
                    address: address.clone(),
                    fingerprint: client
                        .as_ref()
                        .and_then(Client::server_identity)
                        .map(|identity| identity.fingerprint.clone()),
                    offline,
                    history: history_settings.clone(),
                }),
                window,
                cx,
            );
            if page == Page::Settings {
                view.opened(window, cx);
            }
        });
        let owner = cx.entity();
        let navigation = cx.new(|cx| SessionBar::new(&owner, None, cx));
        let host_bar = cx.new(|cx| SessionBar::new(&owner, Some(&dashboard), cx));
        self.session = Some(Session {
            nav_expanded: false,
            navigation,
            host_bar,
            address,
            page,
            dashboard,
            services,
            history_settings,
            preferences,
            client,
            sources,
            connection_status,
        });
        cx.notify();
    }

    fn history_change(
        &mut self,
        change: HistorySettingsChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = &mut self.session else {
            return;
        };
        let preferences_changed = matches!(&change, HistorySettingsChange::Preferences(_));
        let clear = matches!(&change, HistorySettingsChange::CacheCleared);
        if let HistorySettingsChange::Preferences(preferences) = change {
            session.preferences = preferences;
            session.sources.sync = session
                .client
                .as_ref()
                .and_then(|client| client.history_sync(session.preferences.cache));
        }
        if preferences_changed {
            session.history_settings.update(cx, |view, cx| {
                view.apply_preferences(session.preferences, window, cx);
                view.set_sources(session.sources.clone(), cx);
            });
            if session.page == Page::Settings {
                self.settings.update(cx, |view, cx| view.opened(window, cx));
            }
        }
        session.dashboard.update(cx, |view, cx| {
            view.history_sources(
                self.runtime.clone(),
                session.sources.clone(),
                session.preferences,
                clear || preferences_changed,
                cx,
            )
        });
        cx.notify();
    }

    fn show_services(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(session) = &mut self.session
            && session.page != Page::Services
            && let Some(services) = &session.services
            && let Some(client) = &session.client
        {
            session.page = Page::Services;
            session
                .dashboard
                .update(cx, |view, cx| view.set_active(false, cx));
            services.update(cx, |view, cx| view.refresh(window, cx));
            LastScreen::remember(client, Page::Services, cx);
            self.start_slide(point(px(28.), px(0.)), false);
            cx.notify();
        }
    }

    fn show_dashboard(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(session) = &mut self.session
            && session.page != Page::Dashboard
        {
            session.page = Page::Dashboard;
            session
                .dashboard
                .update(cx, |view, cx| view.set_active(true, cx));
            if let Some(client) = &session.client {
                LastScreen::remember(client, Page::Dashboard, cx);
            }
            self.start_slide(point(px(-28.), px(0.)), false);
            cx.notify();
        }
    }

    fn show_settings(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings(window, cx);
    }

    /// 打开设置页。窗口按钮和 macOS 应用菜单共用。
    pub(crate) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match &mut self.session {
            Some(session) if session.page != Page::Settings => {
                session.page = Page::Settings;
                session
                    .dashboard
                    .update(cx, |view, cx| view.set_active(false, cx));
                if let Some(client) = &session.client {
                    LastScreen::remember(client, Page::Settings, cx);
                }
                self.start_slide(point(px(28.), px(0.)), false);
            }
            None if !self.login_settings => self.login_settings = true,
            _ => return,
        }
        self.settings.update(cx, |view, cx| view.opened(window, cx));
        cx.notify();
    }

    fn list_offline(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.opening_offline {
            return;
        }
        self.opening_offline = true;
        let task = self.runtime.spawn(HistoryCache::list_pinned());
        cx.spawn_in(window, async move |this, cx| {
            let result = task
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r.map_err(|e| e.to_string()));
            let _ = this.update_in(cx, |view, _, cx| {
                view.opening_offline = false;
                if view.session.is_none() {
                    match result {
                        Ok(items) => view.offline_choices = Some(items),
                        Err(err) => view
                            .notices
                            .error(format!("无法读取离线历史列表：{err}"), cx),
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn open_offline(&mut self, saved: SavedHistory, window: &mut Window, cx: &mut Context<Self>) {
        if self.opening_offline || self.session.is_some() {
            return;
        }
        self.opening_offline = true;
        let epoch = self.session_epoch;
        let address = saved.address.clone();
        let task = self.runtime.spawn(async move {
            let preferences = HistoryPreferences::load().await.unwrap_or_default();
            let cache =
                HistoryCache::open_saved(&saved.fingerprint, saved.store_id, preferences.cache)
                    .await?;
            let anchor = cache
                .latest_cached_sample_ms()
                .await?
                .or(cache
                    .extent()
                    .await?
                    .map(|range| range.to.saturating_sub(1)))
                .or(saved.last_sync_ms);
            Ok::<_, client::history::HistoryError>((cache, anchor, preferences))
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r.map_err(|e| e.to_string()));
            let _ = this.update_in(cx, |view, window, cx| {
                view.opening_offline = false;
                if view.session_epoch == epoch && view.session.is_none() {
                    match result {
                        Ok((cache, anchor, preferences)) => view.make_session(
                            SessionStart {
                                address,
                                page: Page::Dashboard,
                                client: None,
                                offline: Some((cache, anchor)),
                                preferences,
                            },
                            window,
                            cx,
                        ),
                        Err(err) => view.notices.error(format!("无法打开离线历史：{err}"), cx),
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn leave_session(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.session = None;
        self.settings
            .update(cx, |view, cx| view.set_session(None, window, cx));
        self.slide = None;
        self.session_epoch = self.session_epoch.wrapping_add(1);
        cx.remove_global::<LastScreen>();
        cx.notify();
    }

    fn start_slide(&mut self, travel: Point<Pixels>, whole_view: bool) {
        self.slide = Some(PageSlide {
            id: self.slide.map_or(0, |slide| slide.id.wrapping_add(1)),
            travel,
            whole_view,
        });
    }
}

fn slide_in(content: AnyElement, slide: Option<PageSlide>, cx: &App) -> AnyElement {
    let Some(slide) = slide.filter(|_| !cx.reduce_motion()) else {
        return content;
    };
    div()
        .relative()
        .size_full()
        .overflow_hidden()
        .child(div().absolute().size_full().child(content).with_animation(
            ("page-enter", slide.id),
            Animation::new(Duration::from_millis(175)).with_easing(cubic_bezier(0.1, 0.9, 0.2, 1.)),
            move |element, progress| {
                let remaining = 1. - progress;
                element
                    .left(slide.travel.x * remaining)
                    .top(slide.travel.y * remaining)
            },
        ))
        .into_any_element()
}

/// 趋势动画不改变导航或主机栏。只在切页、状态或刷新间隔变化时重建这些控件。
struct SessionBar {
    owner: WeakEntity<RemoteHelper>,
    is_host: bool,
}

impl SessionBar {
    fn new(
        owner: &Entity<RemoteHelper>,
        interval_source: Option<&Entity<Dashboard>>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(owner, |_, _, cx| cx.notify()).detach();
        if let Some(dashboard) = interval_source {
            cx.observe(dashboard, |_, _, cx| cx.notify()).detach();
        }
        Self {
            owner: owner.downgrade(),
            is_host: interval_source.is_some(),
        }
    }
}

impl Render for SessionBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(owner) = self.owner.upgrade() else {
            return div();
        };
        let Some(session) = &owner.read(cx).session else {
            return div();
        };
        let offline = session.sources.offline.is_some();
        let dark = cx.theme().is_dark();
        let host = || {
            h_flex()
                .min_w_0()
                .flex_1()
                .gap_2()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(Icon::from(IconName::Server).small())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(session.address.clone()),
                )
        };
        let interval = || {
            (session.page == Page::Dashboard && !offline)
                .then(|| Dashboard::interval_control(&session.dashboard, cx))
        };
        let bar = h_flex()
            .size_full()
            .px_4()
            .gap_2()
            .border_color(cx.theme().border);
        if self.is_host && !dark {
            return bar.border_t_1().child(host()).children(interval());
        }

        let navigation = || {
            let expanded = session.nav_expanded;
            let tab = |page, id: &'static str, label: &'static str, icon: IconName| {
                let active = session.page == page;
                let button = Button::new(id)
                    .small()
                    .with_variant(nav_variant(active, cx));
                if !dark {
                    return button
                        .h(px(32.))
                        .px_3()
                        .rounded(px(8.))
                        .icon(icon)
                        .label(label);
                }
                button
                    .h(px(36.))
                    .px_0()
                    .w_full()
                    .rounded(px(4.))
                    .text_color(cx.theme().foreground)
                    .accessibility_label(label)
                    .when(!expanded, |button| button.tooltip(label))
                    .child(
                        h_flex()
                            .size_full()
                            .gap(px(5.))
                            .child(
                                div()
                                    .w(px(3.))
                                    .h(px(16.))
                                    .rounded_full()
                                    .when(active, |mark| mark.bg(cx.theme().primary)),
                            )
                            .child(Icon::from(icon).size(px(16.)))
                            .when(expanded, |item| item.child(div().pl_1().child(label))),
                    )
            };
            let nav = if dark {
                v_flex().size_full().px(px(4.)).py_1().gap_1().child(
                    Button::new("toggle-navigation")
                        .ghost()
                        .size(px(32.))
                        .icon(IconName::Menu)
                        .tooltip(if expanded {
                            "收起导航"
                        } else {
                            "展开导航"
                        })
                        .on_click(window.listener_for(&owner, |view, _, _, cx| {
                            if let Some(session) = &mut view.session {
                                session.nav_expanded = !session.nav_expanded;
                                cx.notify();
                            }
                        })),
                )
            } else {
                h_flex().gap_2()
            };
            nav.child(
                tab(Page::Dashboard, "dashboard", "监控", IconName::Activity)
                    .on_click(window.listener_for(&owner, RemoteHelper::show_dashboard)),
            )
            .children((!offline).then(|| {
                tab(Page::Services, "services", "服务", IconName::Boxes)
                    .on_click(window.listener_for(&owner, RemoteHelper::show_services))
            }))
            .when(dark, |nav| nav.child(div().flex_1()))
            .child(
                tab(Page::Settings, "settings", "设置", IconName::Settings)
                    .on_click(window.listener_for(&owner, RemoteHelper::show_settings)),
            )
        };
        if dark && !self.is_host {
            return navigation();
        }

        bar.when(!dark, |bar| {
            bar.border_b_1().bg(cx.theme().group_box.opacity(0.62))
        })
        .when(dark, |bar| bar.px_2())
        .child(brand_mark(if dark { 18. } else { 28. }, cx))
        .child(
            div()
                .text_sm()
                .when(dark, |title| title.text_xs())
                .when(!dark, |title| title.font_semibold())
                .child("RemoteHelper"),
        )
        .when(!dark, |bar| {
            bar.child(div().mx_2().w(px(1.)).h(px(18.)).bg(cx.theme().border))
                .child(navigation())
        })
        .child(div().flex_1())
        .when(dark, |bar| {
            bar.child(
                host()
                    .flex_basis(px(376.))
                    .max_w(px(376.))
                    .h(px(28.))
                    .px_3()
                    .rounded(px(4.))
                    .bg(cx.theme().muted),
            )
            .child(div().flex_1())
            .children(interval())
        })
        .when(offline, |bar| {
            bar.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("离线历史"),
            )
        })
        .when(!offline, |bar| bar.child(session.connection_status.clone()))
        .child(
            Button::new("leave-session")
                .label(if offline {
                    "返回登录"
                } else {
                    "切换主机"
                })
                .icon(Icon::from(if offline {
                    IconName::ArrowLeft
                } else {
                    IconName::ArrowRightLeft
                }))
                .ghost()
                .small()
                .when(dark, |button| button.xsmall().h(px(28.)).px_2())
                .on_click(window.listener_for(&owner, RemoteHelper::leave_session)),
        )
    }
}

impl Render for RemoteHelper {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match &self.session {
            None if self.login_settings => v_flex()
                .size_full()
                .child(
                    h_flex()
                        .h(px(48.))
                        .px_3()
                        .flex_shrink_0()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .child(
                            Button::new("settings-return-login")
                                .icon(Icon::from(IconName::ArrowLeft))
                                .label("返回登录")
                                .ghost()
                                .small()
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.login_settings = false;
                                    cx.notify();
                                })),
                        ),
                )
                .child(div().flex_1().min_h_0().child(self.settings.clone()))
                .into_any_element(),
            None => v_flex()
                .size_full()
                .child(div().flex_1().min_h_0().child(self.render_login(cx)))
                .child(
                    v_flex()
                        .px_4()
                        .pb_4()
                        .items_center()
                        .gap_1()
                        .max_h(px(170.))
                        .id("offline-history-list")
                        .overflow_y_scroll()
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    Button::new("offline-history")
                                        .icon(Icon::from(IconName::Archive))
                                        .label(if self.opening_offline {
                                            "正在读取缓存…"
                                        } else {
                                            "离线历史"
                                        })
                                        .ghost()
                                        .small()
                                        .on_click(cx.listener(Self::list_offline)),
                                )
                                .child(
                                    Button::new("login-settings")
                                        .icon(Icon::from(IconName::Settings))
                                        .label("设置")
                                        .ghost()
                                        .small()
                                        .on_click(cx.listener(Self::show_settings)),
                                ),
                        )
                        .children(
                            self.offline_choices
                                .as_ref()
                                .filter(|items| items.is_empty())
                                .map(|_| div().text_xs().child("暂无可离线查看的已验证历史缓存")),
                        )
                        .children(self.offline_choices.iter().flatten().enumerate().map(
                            |(index, saved)| {
                                let label = format!(
                                    "{} · {}… · {}",
                                    saved.address,
                                    &saved.fingerprint[..12],
                                    if saved.current_pin {
                                        "当前绑定"
                                    } else {
                                        "旧绑定"
                                    }
                                );
                                let saved = saved.clone();
                                Button::new(("offline-cache", index))
                                    .label(label)
                                    .ghost()
                                    .small()
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        view.open_offline(saved.clone(), window, cx)
                                    }))
                            },
                        )),
                )
                .into_any_element(),
            Some(session) => {
                let bar = |height| {
                    StyleRefinement::default()
                        .w_full()
                        .h(px(height))
                        .flex_shrink_0()
                };
                let page = match session.page {
                    Page::Dashboard => session.dashboard.clone().into_any_element(),
                    Page::Services => session.services.clone().unwrap().into_any_element(),
                    Page::Settings => self.settings.clone().into_any_element(),
                };
                let page = div().min_h_0().min_w_0().flex_1().child(slide_in(
                    page,
                    self.slide.filter(|slide| !slide.whole_view),
                    cx,
                ));
                let frame = v_flex().size_full();
                let content = if cx.theme().is_dark() {
                    let width = if session.nav_expanded { 156. } else { 40. };
                    frame
                        .child(session.host_bar.clone().cached(bar(40.)))
                        .child(
                            h_flex()
                                .items_stretch()
                                .min_h_0()
                                .flex_1()
                                .child(
                                    session.navigation.clone().cached(
                                        StyleRefinement::default()
                                            .w(px(width))
                                            .h_full()
                                            .flex_shrink_0(),
                                    ),
                                )
                                .child(
                                    page.bg(cx.theme().background)
                                        .rounded_tl(px(8.))
                                        .overflow_hidden(),
                                ),
                        )
                } else {
                    frame
                        .child(session.navigation.clone().cached(bar(52.)))
                        .child(page)
                        .child(session.host_bar.clone().cached(bar(32.)))
                }
                .into_any_element();
                slide_in(content, self.slide.filter(|slide| slide.whole_view), cx)
            }
        };
        div()
            .size_full()
            .text_color(cx.theme().foreground)
            .child(content)
    }
}
