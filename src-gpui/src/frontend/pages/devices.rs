//! Small peripheral lists share the shell search and toolbar. Only the
//! worker enumerates devices; painting reads an immutable snapshot.
use super::*;
use crate::frontend::{layout::anchor_probe, widgets::Tone};
use argus_core::devices::{Connection, Device, Kind, Monitor, Transport};
use argus_view_logic::devices::{Column, Preference, Preferences, Row as Peripheral, Sort, order};
use sha2::{Digest, Sha256};

pub(in crate::frontend) const ALIAS: &str = "deviceAlias";
const PREFS: &str = "devicePreferences";
const SORT: &str = "deviceSort";
const CARD: &str = "deviceCard";
const ALERTS: &str = "deviceAlerts";
pub(in crate::frontend) const LEVEL: &str = "deviceAlertLevel";

#[derive(Clone, PartialEq)]
pub(in crate::frontend) struct TrayBattery {
    pub glyph: &'static str,
    pub name: String,
    pub percent: u8,
    pub charging: bool,
}

#[derive(Default)]
pub(in crate::frontend) struct State {
    monitor: Option<Monitor>,
    alerts: argus_view_logic::devices::LowBattery,
    reviewed: Option<Arc<[Device]>>,
    pub(in crate::frontend) notices: usize,
    pub(in crate::frontend) snapshot: Arc<[Device]>,
    ready: bool,
    card_until: Option<Instant>,
    show_hidden: bool,
    scroll: ScrollHandle,
    pub(in crate::frontend) editing: Option<String>,
}

impl State {
    fn suspend(&mut self) {
        if self.monitor.take().is_some() {
            self.snapshot = Arc::default();
            self.ready = false;
            self.card_until = None;
        }
    }

    pub(in crate::frontend) fn leave(&mut self) {
        self.editing = None;
        self.show_hidden = false;
    }
}

fn kind_info(kind: Kind) -> (&'static str, &'static str) {
    match kind {
        Kind::Mouse => ("MouseIcon", "shell.devices.mouse"),
        Kind::Keyboard => ("KeyboardIcon", "shell.devices.keyboard"),
        Kind::Headset => ("HeadphonesIcon", "shell.devices.headset"),
        Kind::Gamepad => ("GamepadIcon", "shell.devices.gamepad"),
        Kind::Speaker => ("SpeakerIcon", "shell.devices.speaker"),
        Kind::Audio => ("SpeakerIcon", "shell.devices.audio"),
    }
}

fn device_key(d: &Device) -> String {
    // Never put addresses or USB instance paths in preference exports.
    use std::fmt::Write;
    let mut key = String::with_capacity(64);
    for byte in Sha256::digest(d.id.as_bytes()) {
        write!(key, "{byte:02x}").unwrap();
    }
    key
}

fn present<'a>(device: &'a Device, prefs: &Preferences) -> Peripheral<'a> {
    let key = device_key(device);
    let preference = prefs.get(&key).cloned().unwrap_or_default();
    let kind = label(kind_info(device.kind).1);
    let name = if !preference.alias.is_empty() {
        preference.alias.clone()
    } else if device.transport == Transport::Receiver
        && device.kind == Kind::Mouse
        && device.id.starts_with(r"USB\VID_373B&PID_10C9\")
        && device
            .name
            .trim()
            .eq_ignore_ascii_case("NK mouse NANO dongle")
    {
        label("shell.devices.atkMouse")
    } else if device.name.trim().is_empty() {
        kind.clone()
    } else {
        device.name.clone()
    };
    let status = label(match device.connection {
        Connection::Connected if device.battery.is_some_and(|b| b.charging == Some(true)) => {
            "performance.battery.state.charging"
        }
        Connection::Connected => "connections.state.established",
        Connection::Disconnected => "components.metrics.absent",
        Connection::Unresponsive => "shell.devices.noReply",
        Connection::Unknown => "common.none",
    });
    let transport = match device.transport {
        Transport::Usb => "USB".into(),
        Transport::Bluetooth => label("shell.devices.bluetooth"),
        Transport::Receiver => label("shell.devices.receiver"),
    };
    Peripheral {
        device,
        key,
        preference,
        name,
        kind,
        status,
        transport,
    }
}

impl Desktop {
    fn alert_level(&self) -> u8 {
        argus_view_logic::devices::alert_level(self.prefs.get(LEVEL, 20))
    }

    pub(in crate::frontend) fn set_device_level(&mut self, level: u8, cx: &mut Context<Self>) {
        self.prefs.set(ALERTS, level != 0);
        if level != 0 {
            self.prefs
                .set(LEVEL, argus_view_logic::devices::alert_level(level));
        }
        self.peripherals.reviewed = None;
        cx.notify();
    }
    pub(in crate::frontend) fn open_peripherals(&mut self, cx: &mut Context<Self>) {
        self.ensure_monitor(true, cx)
    }

    fn ensure_monitor(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.options.fixture.is_some() {
            self.peripherals.ready = true;
            return;
        }
        if let Some(worker) = &self.peripherals.monitor {
            worker.set_active(active);
        } else if !self.peripherals.ready {
            let host = self.host.clone();
            self.peripherals.monitor = Monitor::with_changes(active, move || {
                host.emit(crate::native_runtime::HostEvent::PeripheralUpdate);
            })
            .ok();
            self.peripherals.ready = self.peripherals.monitor.is_none();
            cx.notify();
        }
    }

    // Use the shell's existing hover delay for I/O. Even if the hover is
    // cancelled the next desktop tick after this deadline restores idle mode.
    pub(in crate::frontend) fn prepare_tray_devices(&mut self, cx: &mut Context<Self>) {
        if self.options.fixture.is_none() && self.prefs.get(CARD, true) {
            self.peripherals.card_until = Some(Instant::now() + Duration::from_millis(1300));
            self.ensure_monitor(true, cx);
        }
    }

    pub(in crate::frontend) fn tray_waiting_for_devices(&self) -> bool {
        self.peripherals.card_until.is_some() && self.prefs.get(CARD, true)
    }

    pub(in crate::frontend) fn accept_peripherals(&mut self, cx: &mut Context<Self>) {
        if let Some(worker) = &self.peripherals.monitor
            && let Some(rows) = worker.changed_since(&self.peripherals.snapshot)
        {
            self.peripherals.snapshot = rows;
            self.peripherals.ready = true;
            if self.nav.page == Page::Devices {
                cx.notify();
            }
            if self.device_card_open(cx) {
                self.refresh_tray(cx);
            }
        }
    }

    pub(in crate::frontend) fn tick_peripherals(&mut self, visible: bool, cx: &mut Context<Self>) {
        let page = visible && self.nav.page == Page::Devices;
        let tray = self.held.settings.tray_visible;
        let card = tray && self.held.settings.tray_card && self.prefs.get(CARD, true);
        let alerts = tray && self.prefs.get(ALERTS, true);
        let hovering = card && self.device_card_open(cx);
        if !page && !card && !alerts {
            self.peripherals.suspend();
            return;
        }
        if self
            .peripherals
            .card_until
            .is_some_and(|end| Instant::now() >= end)
        {
            self.peripherals.card_until = None;
            if hovering {
                self.refresh_tray(cx);
            }
        }
        self.ensure_monitor(
            page || hovering || (card && self.peripherals.card_until.is_some()),
            cx,
        );
        if !alerts {
            self.peripherals.reviewed = None;
            return;
        }
        if self
            .peripherals
            .reviewed
            .as_ref()
            .is_some_and(|old| Arc::ptr_eq(old, &self.peripherals.snapshot))
        {
            return;
        }
        let level = self.alert_level();
        let state = &mut self.peripherals;
        state.reviewed = Some(state.snapshot.clone());
        if !state.snapshot.iter().any(|device| device.battery.is_some()) {
            return;
        }
        let prefs = self.prefs.get(PREFS, Preferences::new());
        let mut warnings = Vec::new();
        for device in state.snapshot.iter().filter(|d| d.battery.is_some()) {
            let row = present(device, &prefs);
            if let Some(b) = device.battery
                && state.alerts.check(&row, level)
            {
                warnings.push(format!("{} {}%", row.name, b.percent));
            }
        }
        if !warnings.is_empty() {
            state.notices += 1;
            if !self.options.test && self.options.fixture.is_none() {
                crate::shell::notify_devices(&label("shell.devices.low"), &warnings.join(" · "));
            }
        }
    }

    pub(in crate::frontend) fn tray_batteries(&self) -> Vec<TrayBattery> {
        if !self.prefs.get(CARD, true) {
            return Vec::new();
        }
        let prefs = self.prefs.get(PREFS, Preferences::new());
        let mut rows: Vec<_> = self
            .peripherals
            .snapshot
            .iter()
            .map(|d| present(d, &prefs))
            .collect();
        argus_view_logic::devices::tray_rows(&mut rows);
        rows.iter()
            .filter_map(|row| {
                let battery = row.device.battery?;
                let short = row.preference.alias.is_empty()
                    && rows
                        .iter()
                        .filter(|other| other.device.kind == row.device.kind)
                        .count()
                        == 1;
                Some(TrayBattery {
                    glyph: kind_info(row.device.kind).0,
                    name: if short {
                        row.kind.clone()
                    } else {
                        row.name.clone()
                    },
                    percent: battery.percent,
                    charging: battery.charging == Some(true),
                })
            })
            .collect()
    }

    pub(in crate::frontend) fn peripheral_controls(&self, cx: &Context<Self>) -> Div {
        let showing = self.peripherals.show_hidden;
        let show = label("shell.devices.show");
        let refresh = label("details.inspector.refresh");
        let toggle = |key: &'static str, glyph: &'static str, title: &'static str| {
            let enabled = self.prefs.get(key, true);
            let text = if key == ALERTS && enabled {
                format!("{} · {}%", label(title), self.alert_level())
            } else {
                label(title)
            };
            self.tool_face(key, "", Some(glyph), enabled)
                .selected(enabled)
                .child(anchor_probe(key, self.nav.anchors.clone()))
                .accessibility_label(text.clone())
                .tooltip(move |w, cx| widgets::tooltip(text.clone(), w, cx))
                .on_click(cx.listener(move |this, _, window, cx| {
                    if key == ALERTS {
                        let current = if enabled { this.alert_level() } else { 0 };
                        let items = std::iter::once(0)
                            .chain(argus_view_logic::devices::ALERT_LEVELS)
                            .map(|n| {
                                let name = if n == 0 {
                                    label("common.off")
                                } else {
                                    format!("{n}%")
                                };
                                MenuItem::new(
                                    name,
                                    FrontendAction::Preference(LEVEL.into(), json!(n)),
                                )
                                .checked(n == current)
                            })
                            .collect();
                        this.open_anchored(
                            items,
                            ALERTS,
                            crate::frontend::layout::Side::Below,
                            window,
                            cx,
                        );
                        return;
                    }
                    this.prefs.set(key, !enabled);
                    this.peripherals.reviewed = None;
                    cx.notify();
                }))
        };
        div()
            .flex()
            .gap(px(8.))
            .child(toggle(CARD, "TrayIcon", "shell.devices.card"))
            .child(toggle(ALERTS, "BellIcon", "shell.devices.alerts"))
            .child(
                self.tool_face(
                    "devices-hidden",
                    "",
                    Some(if showing { "EyeIcon" } else { "EyeOffIcon" }),
                    showing,
                )
                .selected(showing)
                .child(anchor_probe("devices-hidden", self.nav.anchors.clone()))
                .accessibility_label(show.clone())
                .tooltip(move |w, cx| widgets::tooltip(show.clone(), w, cx))
                .on_click(cx.listener(move |this, _, w, cx| {
                    this.finish_alias(false, w, cx);
                    this.peripherals.show_hidden = !showing;
                    cx.notify();
                })),
            )
            .child(
                self.tool_face("devices-refresh", "", Some("RefreshIcon"), false)
                    .child(anchor_probe("devices-refresh", self.nav.anchors.clone()))
                    .accessibility_label(refresh.clone())
                    .tooltip(move |w, cx| widgets::tooltip(refresh.clone(), w, cx))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(m) = &this.peripherals.monitor {
                            m.refresh()
                        } else {
                            this.peripherals.ready = false;
                            this.open_peripherals(cx);
                        }
                    })),
            )
    }

    fn change_peripheral(
        &mut self,
        key: &str,
        edit: impl FnOnce(&mut Preference),
        cx: &mut Context<Self>,
    ) {
        let mut prefs = self.prefs.get(PREFS, Preferences::new());
        let entry = prefs.entry(key.to_owned()).or_default();
        edit(entry);
        if *entry == Preference::default() {
            prefs.remove(key);
        }
        self.prefs.set(PREFS, prefs);
        self.peripherals.reviewed = None;
        cx.notify();
    }

    fn edit_alias(&mut self, key: String, window: &mut Window, cx: &mut Context<Self>) {
        let input = if let Some(input) = self.overlay.inputs.get(ALIAS) {
            input.clone()
        } else {
            let input = cx.new(|cx| InputState::new(window, cx));
            self.subscriptions.push(cx.subscribe_in(
                &input,
                window,
                |this, _, event, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.finish_alias(true, window, cx),
                    InputEvent::Change => cx.notify(),
                    _ => {}
                },
            ));
            self.overlay.inputs.insert(ALIAS.into(), input.clone());
            input
        };
        let prefs = self.prefs.get(PREFS, Preferences::new());
        let alias = prefs.get(&key).map(|p| p.alias.clone()).unwrap_or_default();
        self.peripherals.editing = Some(key);
        input.update(cx, |s, cx| {
            s.set_value(alias, window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    pub(in crate::frontend) fn finish_alias(
        &mut self,
        save: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.peripherals.editing.take() else {
            return;
        };
        if save && let Some(input) = self.overlay.inputs.get(ALIAS) {
            let alias = input
                .read(cx)
                .value()
                .trim()
                .chars()
                .filter(|c| !c.is_control())
                .take(64)
                .collect();
            self.change_peripheral(&key, |p| p.alias = alias, cx);
        }
        self.nav.focus.focus(window, cx);
        cx.notify();
    }

    fn peripheral_action(&self, id: String, glyph: &str, tip: &str, active: bool) -> Button {
        let title = label(tip);
        self.btn_small(id.clone(), "", Some(glyph), Tone::Ghost)
            .when(active, |b| b.bg(self.nav.palette.accent.opacity(0.12)))
            .accessibility_label(title.clone())
            .child(anchor_probe(id, self.nav.anchors.clone()))
            .tooltip(move |w, cx| widgets::tooltip(title.clone(), w, cx))
    }

    fn peripheral_row(
        &self,
        row: &Peripheral<'_>,
        i: usize,
        layout: Widths,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let p = self.nav.palette;
        let hidden = row.preference.hidden;
        let starred = row.preference.starred;
        let key = row.key.clone();
        let online = row.device.connection == Connection::Connected;
        let ink = if online && !hidden { p.ink } else { p.muted };
        let base = div()
            .id(("peripheral", i))
            .flex()
            .items_center()
            .px(px(12.))
            .gap(px(12.))
            .h(px(44.))
            .text_color(ink)
            .hover(move |s| s.bg(p.hover))
            .child(
                icon(
                    kind_info(row.device.kind).0,
                    if online && !hidden { p.accent } else { p.muted },
                )
                .size(px(17.)),
            );
        if self.peripherals.editing.as_ref() == Some(&key)
            && let Some(input) = self.overlay.inputs.get(ALIAS)
        {
            return div().child(
                base.child(
                    self.text_field(
                        input,
                        widgets::input(input),
                        row.device.name.clone().into(),
                        true,
                        window,
                        cx,
                    )
                    .min_w_0()
                    .flex_1(),
                )
                .child(
                    self.peripheral_action(
                        "device-save".into(),
                        "CheckIcon",
                        "common.marks.save",
                        true,
                    )
                    .on_click(cx.listener(|this, _, w, cx| this.finish_alias(true, w, cx))),
                )
                .child(
                    self.peripheral_action(
                        "device-cancel".into(),
                        "CloseIcon",
                        "common.cancel",
                        false,
                    )
                    .on_click(cx.listener(|this, _, w, cx| this.finish_alias(false, w, cx))),
                ),
            );
        }
        let mut tip = row.name.clone();
        if row.name != row.device.name && !row.device.name.is_empty() {
            tip.push_str(&format!(" · {}", row.device.name));
        }
        if layout.link == 0. || layout.status == 0. {
            tip.push_str(&format!("\n{} · {}", row.transport, row.status));
        }
        let name = div()
            .id(("device-name", i))
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(9.))
            .tooltip(move |w, cx| widgets::tooltip(tip.clone(), w, cx))
            .child(div().min_w_0().truncate().child(row.name.clone()))
            .when(
                layout.detail
                    && row.name != row.kind
                    && (row.name == row.device.name || !row.preference.alias.is_empty()),
                |d| {
                    d.child(
                        div()
                            .flex_shrink_0()
                            .text_size(theme::font(12.))
                            .text_color(p.muted)
                            .child(row.kind.clone()),
                    )
                },
            );
        let status = div()
            .flex()
            .items_center()
            .gap(px(7.))
            .w(px(layout.status))
            .flex_shrink_0()
            .child(div().size(px(6.)).rounded_full().bg(if online {
                p.network
            } else {
                p.stroke_strong
            }))
            .child(div().min_w_0().truncate().child(row.status.clone()));
        let battery = div()
            .w(px(layout.battery))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_end()
            .gap(px(10.))
            .font_features(theme::tabular());
        let battery = if let Some(b) = row.device.battery {
            let color = match b.percent {
                0..=10 => p.danger,
                11..=20 => p.io,
                _ => p.accent,
            };
            battery
                .when(layout.battery > 80., |d| {
                    d.child(
                        div()
                            .flex_1()
                            .h(px(4.))
                            .rounded_full()
                            .bg(p.stroke_strong)
                            .child(
                                div()
                                    .h_full()
                                    .rounded_full()
                                    .bg(color)
                                    .w(relative(f32::from(b.percent) / 100.)),
                            ),
                    )
                })
                .child(
                    div()
                        .w(px(44.) + theme::text_growth(13., 3.))
                        .text_right()
                        .when(b.percent <= 20, |d| d.text_color(color))
                        .child(format!("{}%", b.percent)),
                )
        } else {
            battery.text_color(p.faint).child("—")
        };
        let star_key = key.clone();
        let edit_key = key.clone();
        let group = SharedString::from(format!("device-row-{i}"));
        let action = |button: Button, keep: bool| {
            div()
                .when(!keep, |d| {
                    d.opacity(0.).group_hover(group.clone(), |s| s.opacity(1.))
                })
                .child(button)
        };
        let actions = div()
            .flex()
            .gap(px(4.))
            .flex_shrink_0()
            .w(px(80.))
            .child(action(
                self.peripheral_action(
                    format!("device-star-{i}"),
                    if starred {
                        "StarFilledIcon"
                    } else {
                        "StarIcon"
                    },
                    if starred {
                        "shell.devices.unstar"
                    } else {
                        "shell.devices.star"
                    },
                    starred,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.change_peripheral(&star_key, |p| p.starred = !p.starred, cx)
                })),
                starred,
            ))
            .child(action(
                self.peripheral_action(
                    format!("device-edit-{i}"),
                    "PencilIcon",
                    "shell.devices.rename",
                    false,
                )
                .on_click(
                    cx.listener(move |this, _, w, cx| this.edit_alias(edit_key.clone(), w, cx)),
                ),
                false,
            ))
            .child(action(
                self.peripheral_action(
                    format!("device-hide-{i}"),
                    if hidden { "EyeIcon" } else { "EyeOffIcon" },
                    if hidden {
                        "shell.devices.restore"
                    } else {
                        "settings.vitals.hide"
                    },
                    hidden,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.change_peripheral(&key, |p| p.hidden = !p.hidden, cx)
                })),
                hidden,
            ));
        div().child(
            base.group(group)
                .child(name)
                .when(layout.link > 0., |d| {
                    d.child(
                        div()
                            .w(px(layout.link))
                            .flex_shrink_0()
                            .truncate()
                            .child(row.transport.clone()),
                    )
                })
                .when(layout.status > 0., |d| d.child(status))
                .child(battery)
                .child(actions),
        )
    }

    fn peripheral_rows(&self) -> Vec<Peripheral<'_>> {
        let prefs = self.prefs.get(PREFS, Preferences::new());
        let sort = self.prefs.get(SORT, Sort::default());
        let mut rows: Vec<_> = self
            .peripherals
            .snapshot
            .iter()
            .map(|d| present(d, &prefs))
            .filter(|row| row.visible(&self.process.query, self.peripherals.show_hidden))
            .collect();
        order(&mut rows, sort);
        rows
    }
    pub(in crate::frontend) fn inspect_peripherals(&self) -> Value {
        if self.nav.page != Page::Devices || self.options.fixture.is_none() {
            return Value::Null;
        }
        Value::Array(
            self.peripheral_rows()
                .into_iter()
                .map(|r| {
                    json!({
                        "name":r.name,"starred":r.preference.starred,"hidden":r.preference.hidden,
                        "level":r.device.battery.map(|b|b.percent)
                    })
                })
                .collect(),
        )
    }
    pub(super) fn peripheral_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.nav.palette;
        let layout = Widths::new(self.page_bar_width(window).into());
        let sort = self.prefs.get(SORT, Sort::default());
        let rows = self.peripheral_rows();
        let count = rows
            .iter()
            .filter(|r| r.device.connection == Connection::Connected)
            .count();
        let header = |column: Column, key: &'static str, width: f32| {
            let selected = sort.column == column;
            let id = format!("devices-sort-{column:?}");
            div()
                .id(SharedString::from(id.clone()))
                .relative()
                .flex()
                .items_center()
                .gap(px(4.))
                .h_full()
                .min_w_0()
                .cursor_pointer()
                .hover(move |s| s.text_color(p.ink))
                .when(width == 0., |d| d.flex_1())
                .when(width > 0., |d| d.flex_shrink_0().w(px(width)))
                .when(column == Column::Battery, |d| d.justify_end())
                .child(div().min_w_0().truncate().child(label(key)))
                .when(selected, |d| {
                    d.child(
                        icon(
                            if sort.descending {
                                "ChevronDown"
                            } else {
                                "ChevronUp"
                            },
                            p.muted,
                        )
                        .size(px(12.)),
                    )
                })
                .child(anchor_probe(id, self.nav.anchors.clone()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let mut next = sort;
                    next.select(column);
                    this.prefs.set(SORT, next);
                    cx.notify();
                }))
        };
        let head = div()
            .flex()
            .items_center()
            .gap(px(12.))
            .px(px(12.))
            .h(px(36.))
            .flex_shrink_0()
            .text_color(p.muted)
            .border_b_1()
            .border_color(p.stroke)
            .child(header(Column::Name, "common.name", 0.))
            .when(layout.link > 0., |d| {
                d.child(header(Column::Transport, "shell.devices.link", layout.link))
            })
            .when(layout.status > 0., |d| {
                d.child(header(Column::Status, "common.status", layout.status))
            })
            .child(header(
                Column::Battery,
                "performance.battery.level",
                layout.battery,
            ))
            .child(div().w(px(80.)).flex_shrink_0());
        let body = div()
            .id("device-rows")
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.peripherals.scroll)
            .children(
                rows.iter()
                    .enumerate()
                    .map(|(i, r)| self.peripheral_row(r, i, layout, window, cx)),
            )
            .when(rows.is_empty(), |d| {
                d.child(
                    div()
                        .pt(px(44.))
                        .text_center()
                        .text_color(p.muted)
                        .child(label(if self.peripherals.ready {
                            "shell.devices.empty"
                        } else {
                            "details.inspector.loading"
                        })),
                )
            })
            .child(scrollbar::scrollbar(
                "device-scroll",
                &self.peripherals.scroll,
                p.dark,
            ));
        list_frame(p)
            .text_size(theme::font(13.))
            .child(head)
            .child(body)
            .child(list_footer(p).child(tr!("shell.devices.summary", count = count)))
            .into_any_element()
    }
}

#[derive(Clone, Copy)]
struct Widths {
    link: f32,
    status: f32,
    battery: f32,
    detail: bool,
}
impl Widths {
    fn new(w: f32) -> Self {
        Self {
            link: if w >= 660. { (w * 0.17).min(240.) } else { 0. },
            status: if w >= 500. {
                (w * 0.16).clamp(92., 220.)
            } else {
                0.
            },
            battery: if w >= 620. { (w * 0.17).min(190.) } else { 62. },
            detail: w >= 820.,
        }
    }
}
