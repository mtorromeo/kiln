//! The time zone in Settings, on a console where Kiln sets it
//! (`CAPS.time_zone`): a page of regions, then a page of the region's
//! zones. The zones come from [`crate::os::timezone`].

use super::{Action, App, Item, Kind, Page};
use crate::os::timezone::{self, UTC};
use crate::settings::Change;

/// The zone's name in a Settings row.
fn label(zone: &str) -> String {
    if zone == UTC {
        "UTC".to_owned()
    } else {
        timezone::city(zone)
    }
}

impl App {
    /// The zone of `settings.json`, UTC when it has none.
    fn time_zone(&self) -> String {
        if self.finder.prefs().time_zone_name().is_empty() {
            UTC.to_owned()
        } else {
            self.finder.prefs().time_zone_name().to_owned()
        }
    }

    /// Fills an empty `time_zone` key from the firmware's zone, once.
    pub(super) fn init_time_zone(&mut self) {
        if !crate::os::CAPS.time_zone || !self.finder.prefs().time_zone_name().is_empty() {
            return;
        }
        if let Some(zone) = timezone::import(&self.paths) {
            self.finder.apply_setting(Change::TimeZone(zone));
        }
    }

    /// The row of the System section.
    pub(super) fn time_zone_item(&self) -> Item {
        Item::link(tr!("Time zone"), Action::Open(Page::TimeZones)).value(label(&self.time_zone()))
    }

    /// Reads the zones when the page of regions opens.
    pub(super) fn load_time_zones(&mut self) {
        self.time_zones = timezone::list();
    }

    /// UTC, then the regions; or the zones of one region.
    pub(super) fn time_zone_items(&self, region: Option<&str>) -> Vec<Item> {
        let current = self.time_zone();
        let zone_item = |zone: &str, title: String| {
            let item = Item::new(Kind::Plain, title, Action::SetTimeZone(zone.to_owned()));
            if zone == current {
                item.badge(tr!("Current"), 1)
            } else {
                item
            }
        };
        match region {
            Some(region) => self
                .time_zones
                .iter()
                .filter(|z| timezone::region(z) == region)
                .map(|z| zone_item(z, timezone::city(z)))
                .collect(),
            None => {
                let mut items = vec![zone_item(UTC, "UTC".to_owned())];
                let mut regions: Vec<&str> = self
                    .time_zones
                    .iter()
                    .map(|z| timezone::region(z))
                    .collect();
                regions.dedup();
                items.extend(regions.into_iter().map(|r| {
                    let item = Item::link(r, Action::Open(Page::TimeZone(r.to_owned())));
                    if timezone::region(&current) == r {
                        item.value(timezone::city(&current))
                    } else {
                        item
                    }
                }));
                items
            }
        }
    }

    /// The row to select when a time zone page opens: the current zone,
    /// or its region.
    pub(super) fn select_time_zone(&mut self) {
        let current = self.time_zone();
        let region = timezone::region(&current).to_owned();
        if let Some(i) = self.items.iter().position(|it| match &it.action {
            Action::SetTimeZone(z) => *z == current,
            Action::Open(Page::TimeZone(r)) => *r == region,
            _ => false,
        }) && let Some(frame) = self.stack.last_mut()
        {
            frame.selected = i;
        }
    }

    /// Sets the zone, then goes back to Settings.
    pub(super) fn set_time_zone(&mut self, zone: &str) {
        if let Err(e) = timezone::set(zone) {
            tracing::warn!("time zone {zone}: {e}");
            self.toast(tr!("Could not save the settings"));
            return;
        }
        if !self.finder.apply_setting(Change::TimeZone(zone.to_owned())) {
            self.toast(tr!("Could not save the settings"));
        }
        self.clock = crate::console::device::clock();
        while matches!(self.page(), Page::TimeZones | Page::TimeZone(_)) {
            self.stack.pop();
        }
        self.rebuild();
    }
}
