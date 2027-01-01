//! Geri dönünce sayfanın kaldığı yer: kaydırma alanları anahtarlarıyla yazar, dönüşte okur.
//! Yalnız bellekte ve sınırlı: en eski yazılan anahtar düşer.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use slint::ComponentHandle;

use crate::{AppWindow, Place, Places};

const LIMIT: usize = 64;

#[derive(Default)]
struct Memory(VecDeque<(String, Place)>);

impl Memory {
    fn save(&mut self, key: &str, place: Place) {
        if let Some(i) = self.0.iter().position(|(k, _)| k == key) {
            self.0.remove(i);
        }
        self.0.push_back((key.to_string(), place));
        if self.0.len() > LIMIT {
            self.0.pop_front();
        }
    }

    fn recall(&self, key: &str) -> Place {
        self.0
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, p)| p.clone())
            .unwrap_or_default()
    }
}

pub fn wire(ui: &AppWindow) {
    let memory = Rc::new(RefCell::new(Memory::default()));
    let write = memory.clone();
    let places = ui.global::<Places>();
    places.on_save(move |key, place| write.borrow_mut().save(&key, place));
    places.on_recall(move |key| memory.borrow().recall(&key));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_memory_is_bounded_and_keeps_the_newest() {
        let place = |y| Place {
            y,
            ..Default::default()
        };
        let mut m = Memory::default();
        for i in 0..LIMIT + 5 {
            m.save(&format!("k{i}"), place(-(i as f32)));
        }
        m.save("k10", place(-1.5));
        assert_eq!(m.0.len(), LIMIT);
        assert_eq!(m.recall("k0"), Place::default());
        assert_eq!(m.recall("k10").y, -1.5);
    }
}
