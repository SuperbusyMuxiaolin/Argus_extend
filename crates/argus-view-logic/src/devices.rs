//! Local display preferences, filtering and stable device ordering.
use argus_core::devices::{Connection, Device};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Preference {
    pub alias: String,
    pub starred: bool,
    pub hidden: bool,
}
pub type Preferences = BTreeMap<String, Preference>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Column {
    #[default]
    Name,
    Transport,
    Status,
    Battery,
}
#[derive(Default, Clone, Copy, Serialize, Deserialize)]
pub struct Sort {
    pub column: Column,
    pub descending: bool,
}
impl Sort {
    pub fn select(&mut self, column: Column) {
        self.descending = column == self.column && !self.descending;
        self.column = column;
    }
}

pub struct Row<'a> {
    pub device: &'a Device,
    pub key: String,
    pub preference: Preference,
    pub name: String,
    pub kind: String,
    pub transport: String,
    pub status: String,
}
impl Row<'_> {
    pub fn visible(&self, query: &str, show_hidden: bool) -> bool {
        (show_hidden || !self.preference.hidden)
            && query.split_whitespace().all(|part| {
                let part = part.to_lowercase();
                [
                    &self.device.name,
                    &self.name,
                    &self.kind,
                    &self.transport,
                    &self.status,
                ]
                .iter()
                .any(|field| field.to_lowercase().contains(&part))
            })
    }
}
pub fn order(rows: &mut [Row<'_>], sort: Sort) {
    use crate::collation::compare;
    rows.sort_by(|a, b| {
        let rank = |r: &Row<'_>| {
            (
                r.preference.hidden,
                !r.preference.starred,
                sort.column != Column::Status && r.device.connection != Connection::Connected,
            )
        };
        rank(a)
            .cmp(&rank(b))
            .then_with(|| {
                let cmp = match sort.column {
                    Column::Name => compare(&a.name, &b.name),
                    Column::Transport => compare(&a.transport, &b.transport),
                    Column::Status => (a.device.connection != Connection::Connected)
                        .cmp(&(b.device.connection != Connection::Connected))
                        .then_with(|| compare(&a.status, &b.status)),
                    Column::Battery => {
                        let (x, y) = (a.device.battery, b.device.battery);
                        match (x, y) {
                            (Some(x), Some(y)) => x.percent.cmp(&y.percent),
                            _ => return x.is_none().cmp(&y.is_none()),
                        }
                    }
                };
                if sort.descending { cmp.reverse() } else { cmp }
            })
            .then_with(|| compare(&a.name, &b.name))
            .then_with(|| a.key.cmp(&b.key))
    });
}

/// A brief radio dropout, charge bounce or page change must not repeat a warning.
#[derive(Default)]
pub struct LowBattery {
    warned: std::collections::VecDeque<String>,
}
pub const ALERT_LEVELS: [u8; 4] = [10, 15, 20, 30];
pub fn alert_level(value: u8) -> u8 {
    if ALERT_LEVELS.contains(&value) {
        value
    } else {
        20
    }
}
impl LowBattery {
    pub fn check(&mut self, row: &Row<'_>, threshold: u8) -> bool {
        let Some(b) = row.device.battery else {
            return false;
        };
        if row.device.connection != Connection::Connected {
            return false;
        }
        if b.percent >= threshold.saturating_add(5) {
            self.warned.retain(|k| k != &row.key);
        }
        if row.preference.hidden
            || b.charging == Some(true)
            || b.percent > threshold
            || self.warned.contains(&row.key)
        {
            return false;
        }
        if self.warned.len() >= 128 {
            self.warned.pop_front();
        }
        self.warned.push_back(row.key.clone());
        true
    }
}

pub fn tray_rows<'a>(rows: &mut Vec<Row<'a>>) {
    rows.retain(|r| {
        !r.preference.hidden
            && r.device.connection == Connection::Connected
            && r.device.battery.is_some()
    });
    order(
        rows,
        Sort {
            column: Column::Battery,
            descending: false,
        },
    );
    rows.truncate(4);
}

#[cfg(test)]
mod tests {
    use super::*;
    use argus_core::devices::{Battery, Kind, Transport};
    fn device(percent: Option<u8>) -> Device {
        Device {
            id: "demo".into(),
            name: "Original".into(),
            kind: Kind::Mouse,
            transport: Transport::Usb,
            connection: Connection::Connected,
            battery: percent.map(|percent| Battery {
                percent,
                charging: None,
                millivolts: None,
                measured: std::time::Instant::now(),
            }),
        }
    }
    fn row(d: &Device) -> Row<'_> {
        Row {
            device: d,
            key: d.id.clone(),
            name: "Alias".into(),
            preference: Preference::default(),
            kind: "Mouse".into(),
            transport: "USB".into(),
            status: String::new(),
        }
    }
    #[test]
    fn alerts_wait_for_recovery_and_skip_charging_or_hidden_devices() {
        let mut alerts = LowBattery::default();
        let mut d = device(Some(20));
        let mut hidden = row(&d);
        hidden.preference.hidden = true;
        assert!(!alerts.check(&hidden, 20));
        d.battery.as_mut().unwrap().charging = Some(true);
        assert!(!alerts.check(&row(&d), 20));
        assert!(alerts.check(&row(&device(Some(20))), 20));
        for percent in [None, Some(21), Some(19), Some(24), Some(10), Some(25)] {
            assert!(!alerts.check(&row(&device(percent)), 20));
        }
        assert!(alerts.check(&row(&device(Some(0))), 20));
    }
    #[test]
    fn each_threshold_has_its_own_recovery_margin() {
        assert_eq!(alert_level(255), 20);
        for limit in ALERT_LEVELS {
            let mut alerts = LowBattery::default();
            for (delta, expected) in [
                (1, false),
                (0, true),
                (4, false),
                (0, false),
                (5, false),
                (0, true),
            ] {
                assert_eq!(
                    alerts.check(&row(&device(Some(limit + delta))), limit),
                    expected
                );
            }
        }
    }
    #[test]
    fn tray_prioritizes_favorites_then_lowest_charge() {
        let list = [90, 10, 15, 5, 60, 20, 1].map(|n| device(Some(n)));
        let mut rows: Vec<_> = list.iter().map(row).collect();
        rows[0].preference.starred = true;
        rows[6].preference.hidden = true;
        tray_rows(&mut rows);
        assert_eq!(
            rows.iter()
                .map(|r| r.device.battery.unwrap().percent)
                .collect::<Vec<_>>(),
            [90, 5, 10, 15]
        );
    }
    #[test]
    fn alias_keeps_original_searchable_and_hidden_is_opt_in() {
        let d = device(None);
        let mut r = row(&d);
        assert!(r.visible("alia ORIGINAL usb mouse", false));
        assert!(!r.visible("keyboard", true));
        r.preference.hidden = true;
        assert!(!r.visible("", false));
        assert!(r.visible("", true));
    }
    #[test]
    fn turning_the_status_order_moves_disconnected_devices_first() {
        let a = device(Some(54));
        let mut b = device(None);
        b.connection = Connection::Disconnected;
        let mut rows = [row(&b), row(&a)];
        let mut sort = Sort::default();
        sort.select(Column::Status);
        order(&mut rows, sort);
        assert_eq!(rows[0].device.connection, Connection::Connected);
        sort.select(Column::Status);
        order(&mut rows, sort);
        assert_eq!(rows[0].device.connection, Connection::Disconnected);
    }
    #[test]
    fn preference_round_trip_preserves_each_device() {
        let mut prefs = Preferences::new();
        prefs.insert(
            "a".into(),
            Preference {
                alias: "Desk".into(),
                starred: true,
                hidden: false,
            },
        );
        prefs.insert(
            "b".into(),
            Preference {
                hidden: true,
                ..Default::default()
            },
        );
        let loaded: Preferences =
            serde_json::from_value(serde_json::to_value(&prefs).unwrap()).unwrap();
        assert!(prefs == loaded);
    }
    #[test]
    fn stars_win_and_unknown_charge_sorts_last_in_both_directions() {
        let (a, b, c) = (device(Some(15)), device(None), device(Some(90)));
        let mut rows = [row(&a), row(&b), row(&c)];
        let mut sort = Sort::default();
        sort.select(Column::Battery);
        for first in [15, 90] {
            order(&mut rows, sort);
            assert_eq!(rows[0].device.battery.unwrap().percent, first);
            assert!(rows[2].device.battery.is_none());
            sort.select(Column::Battery);
        }
        rows[2].preference.starred = true;
        order(&mut rows, sort);
        assert!(rows[0].preference.starred);
    }
}
