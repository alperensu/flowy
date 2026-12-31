use super::Shared;
use flowy_app::{AppState, bridge::post, i18n::t};
use flowy_core::AppCommand;
use slint::ComponentHandle;
use std::collections::HashMap;
use zbus::{
    blocking::{Connection, Proxy},
    zvariant::{ObjectPath, Value},
};

const ITEM: &str = "/StatusNotifierItem";
const MENU: &str = "/MenuBar";
const WATCHER: &str = "org.kde.StatusNotifierWatcher";
type Props = HashMap<&'static str, Value<'static>>;
type Layout = (i32, Props, Vec<Value<'static>>);

struct Icon(Shared);

impl Icon {
    fn title_text(&self) -> String {
        let state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let Some(track) = state.now.as_ref().and_then(|n| n.track.as_ref()) else {
            return "Flowy".to_owned();
        };
        let artists = track
            .artists
            .iter()
            .map(|a| a.name.as_str())
            .collect::<Vec<_>>();
        flowy_app::window::tray_tooltip(&artists, &track.title)
    }
}

#[zbus::interface(name = "org.kde.StatusNotifierItem")]
impl Icon {
    fn activate(&self, _x: i32, _y: i32) {
        super::raise();
    }
    fn secondary_activate(&self, _x: i32, _y: i32) {
        action(1);
    }
    fn context_menu(&self, _x: i32, _y: i32) {}
    fn scroll(&self, _delta: i32, _orientation: &str) {}
    #[zbus(property)]
    fn category(&self) -> &str {
        "ApplicationStatus"
    }
    #[zbus(property)]
    fn id(&self) -> &str {
        "flowy"
    }
    #[zbus(property)]
    fn title(&self) -> &str {
        "Flowy"
    }
    #[zbus(property)]
    fn status(&self) -> &str {
        "Active"
    }
    #[zbus(property)]
    fn window_id(&self) -> u32 {
        0
    }
    #[zbus(property)]
    fn icon_name(&self) -> &str {
        "flowy"
    }
    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
        let bytes = include_bytes!("../../ui/brand/flowy-icon-256.png");
        let Ok(image) = image::load_from_memory(bytes) else {
            return Vec::new();
        };
        let mut pixels = image.thumbnail(48, 48).into_rgba8().into_raw();
        for pixel in pixels.chunks_exact_mut(4) {
            pixel.rotate_right(1);
        }
        vec![(48, 48, pixels)]
    }
    #[zbus(property)]
    fn tool_tip(&self) -> (String, Vec<(i32, i32, Vec<u8>)>, String, String) {
        ("flowy".into(), Vec::new(), self.title_text(), String::new())
    }
    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn menu(&self) -> ObjectPath<'static> {
        ObjectPath::try_from(MENU).expect("menü yolu")
    }
}

fn action(id: i32) {
    match id {
        1 => post(|sh| sh.send(AppCommand::TogglePlay)),
        2 => post(|sh| sh.send(AppCommand::Next)),
        3 => post(|sh| sh.send(AppCommand::Prev)),
        5 => {
            let _ = slint::invoke_from_event_loop(|| {
                if let Some(ui) = crate::sh_ui() {
                    ui.global::<AppState>().invoke_toggle_mini();
                }
            });
        }
        6 => super::raise(),
        7 => super::quit(),
        _ => {}
    }
}

struct Menu(Shared);
impl Menu {
    fn rows(&self) -> Vec<Props> {
        let s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let toggle = if s.status() == "Playing" {
            "Duraklat"
        } else {
            "Oynat"
        };
        [
            toggle,
            "Sonraki",
            "Önceki",
            "",
            "Mini oynatıcı",
            "Flowy'yi göster",
            "Çıkış",
        ]
        .into_iter()
        .enumerate()
        .map(|(index, label)| {
            if label.is_empty() {
                Props::from([("type", Value::from("separator"))])
            } else {
                Props::from([
                    ("label", Value::from(t(label).to_string())),
                    ("enabled", Value::from(index >= 4 || s.has_track())),
                ])
            }
        })
        .collect()
    }
}

#[zbus::interface(name = "com.canonical.dbusmenu")]
impl Menu {
    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }
    #[zbus(property)]
    fn text_direction(&self) -> &str {
        "ltr"
    }
    #[zbus(property)]
    fn status(&self) -> &str {
        "normal"
    }
    #[zbus(property)]
    fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }

    fn get_layout(
        &self,
        parent_id: i32,
        recursion_depth: i32,
        _property_names: Vec<String>,
    ) -> (u32, Layout) {
        let rows = self.rows();
        let root = Props::from([("children-display", Value::from("submenu"))]);
        let layout = if parent_id == 0 {
            let children = if recursion_depth == 0 {
                Vec::new()
            } else {
                rows.into_iter()
                    .enumerate()
                    .map(|(i, row)| Value::from((i as i32 + 1, row, Vec::<Value<'static>>::new())))
                    .collect()
            };
            (0, root, children)
        } else {
            let props = rows
                .into_iter()
                .nth(parent_id.saturating_sub(1) as usize)
                .unwrap_or_default();
            (parent_id, props, Vec::new())
        };
        (1, layout)
    }

    fn get_group_properties(
        &self,
        ids: Vec<i32>,
        _property_names: Vec<String>,
    ) -> Vec<(i32, Props)> {
        self.rows()
            .into_iter()
            .enumerate()
            .filter_map(|(index, row)| {
                let id = index as i32 + 1;
                (ids.is_empty() || ids.contains(&id)).then_some((id, row))
            })
            .collect()
    }

    fn get_property(&self, id: i32, name: &str) -> zbus::fdo::Result<Value<'static>> {
        self.get_layout(id, 0, Vec::new())
            .1
            .1
            .remove(name)
            .ok_or_else(|| zbus::fdo::Error::UnknownProperty(name.into()))
    }

    fn event(&self, id: i32, event_id: &str, _data: Value<'_>, _timestamp: u32) {
        if event_id == "clicked" {
            action(id);
        }
    }

    fn event_group(&self, events: Vec<(i32, String, Value<'_>, u32)>) -> Vec<i32> {
        for (id, event, data, time) in events {
            self.event(id, &event, data, time);
        }
        Vec::new()
    }

    fn about_to_show(&self, _id: i32) -> bool {
        true
    }
    fn about_to_show_group(&self, ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        (ids, Vec::new())
    }
}

pub struct Tray {
    icon: Icon,
    rows: Vec<Props>,
    tip: String,
    owner: Option<zbus::names::OwnedUniqueName>,
    revision: u32,
}

impl Tray {
    pub fn install(bus: &Connection, state: &Shared) -> zbus::Result<Self> {
        bus.object_server().at(ITEM, Icon(state.clone()))?;
        bus.object_server().at(MENU, Menu(state.clone()))?;
        Ok(Self {
            icon: Icon(state.clone()),
            rows: Vec::new(),
            tip: String::new(),
            owner: None,
            revision: 1,
        })
    }

    pub fn register(&mut self, bus: &Connection) -> bool {
        let owner = self.registered_owner(bus);
        self.owner = owner;
        self.owner.is_some()
    }

    fn registered_owner(&self, bus: &Connection) -> Option<zbus::names::OwnedUniqueName> {
        let dbus = zbus::blocking::fdo::DBusProxy::new(bus).ok()?;
        let owner = dbus.get_name_owner(WATCHER.try_into().ok()?).ok()?;
        // Özellik ve kayıt aynı örneğe gitsin. İki yoklama arasında yeniden başlamış olabilir.
        let watcher = Proxy::new(bus, owner.as_str(), "/StatusNotifierWatcher", WATCHER).ok()?;
        if !watcher
            .get_property::<bool>("IsStatusNotifierHostRegistered")
            .ok()?
        {
            return None;
        }
        if self.owner.as_ref() != Some(&owner) {
            let name = bus.unique_name()?;
            watcher
                .call::<_, _, ()>("RegisterStatusNotifierItem", &name.as_str())
                .ok()?;
        }
        drop(watcher);
        Some(owner)
    }

    pub fn update(&mut self, bus: &Connection) {
        let tip = self.icon.title_text();
        if self.tip != tip {
            self.tip = tip;
            let _ = bus.emit_signal(
                None::<&str>,
                ITEM,
                "org.kde.StatusNotifierItem",
                "NewToolTip",
                &(),
            );
        }
        let rows = Menu(self.icon.0.clone()).rows();
        if self.rows != rows {
            self.rows = rows;
            self.revision = self.revision.wrapping_add(1);
            let _ = bus.emit_signal(
                None::<&str>,
                MENU,
                "com.canonical.dbusmenu",
                "LayoutUpdated",
                &(self.revision, 0i32),
            );
        }
    }
}
