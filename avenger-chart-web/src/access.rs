//! The canvas remains the one tab stop. While a dropdown holds focus it is a
//! select-only combobox. Its listbox lives beside it in the same DOM root.
use avenger_chart_app::DropdownSnapshot;
use wasm_bindgen::JsValue;
use web_sys::{Element, HtmlCanvasElement};

const ATTRS: [&str; 10] = [
    "role",
    "aria-label",
    "aria-labelledby",
    "aria-describedby",
    "aria-expanded",
    "aria-controls",
    "aria-haspopup",
    "aria-activedescendant",
    "aria-description",
    "aria-disabled",
];

#[derive(Default)]
pub(super) struct Mirror {
    original: Option<Vec<Option<String>>>,
    list: Option<Element>,
    last: Option<DropdownSnapshot>,
}

impl Mirror {
    pub fn clear(&mut self, canvas: &HtmlCanvasElement) {
        if let Some(el) = self.list.take() {
            el.remove();
        }
        self.last = None;
        if let Some(original) = self.original.take() {
            for (key, value) in ATTRS.into_iter().zip(original) {
                if let Some(saved) = value {
                    let _ = canvas.set_attribute(key, &saved);
                } else {
                    let _ = canvas.remove_attribute(key);
                }
            }
        }
    }
    pub fn sync(
        &mut self,
        canvas: &HtmlCanvasElement,
        id: u32,
        now: Option<DropdownSnapshot>,
    ) -> Result<(), JsValue> {
        let Some(now) = now else {
            self.clear(canvas);
            return Ok(());
        };
        if self.last.as_ref().is_some_and(|old| old.same(&now)) {
            return Ok(());
        }
        let (Some(doc), Some(parent)) = (canvas.owner_document(), canvas.parent_node()) else {
            return Ok(());
        };
        self.original
            .get_or_insert_with(|| ATTRS.map(|k| canvas.get_attribute(k)).into());
        let f = &now.field;
        let name = &f.menu.name;
        let (value, missing) = f.value();
        canvas.set_attribute("role", "combobox")?;
        // Host references take precedence over the focused field's name and value.
        canvas.remove_attribute("aria-labelledby")?;
        canvas.remove_attribute("aria-describedby")?;
        canvas.set_attribute("aria-label", name)?;
        canvas.set_attribute(
            "aria-description",
            &format!("{value}{}", if missing { ", unavailable" } else { "" }),
        )?;
        canvas.set_attribute("aria-haspopup", "listbox")?;
        canvas.set_attribute("aria-disabled", "false")?;
        canvas.set_attribute(
            "aria-expanded",
            if now.cursor.is_some() {
                "true"
            } else {
                "false"
            },
        )?;
        let prefix = format!("avenger-{id}-choices");
        canvas.set_attribute("aria-controls", &prefix)?;
        let list = if let Some(list) = &self.list {
            list.clone()
        } else {
            let list = doc.create_element("div")?;
            list.set_id(&prefix);
            list.set_attribute("style","position:absolute;width:1px;height:1px;overflow:hidden;clip-path:inset(50%);white-space:nowrap;pointer-events:none")?;
            list.set_attribute("role", "listbox")?;
            parent.append_child(&list)?;
            self.list = Some(list.clone());
            list
        };
        list.set_attribute("aria-label", name)?;
        let row_id = |i: usize| format!("{prefix}-{i}");
        // Retain nodes while moving within a painted window. An active row
        // outside that window still needs a live descendant.
        if !self.last.as_ref().is_some_and(|old| old.same_window(&now)) {
            canvas.remove_attribute("aria-activedescendant")?;
            list.set_text_content(None);
            let mut indices = now.visible.clone().collect::<Vec<_>>();
            if let Some(i) = now.cursor.filter(|i| !now.visible.contains(i)) {
                indices.push(i);
                indices.sort_unstable();
            }
            let mut section = list.clone();
            let mut group = "";
            for i in indices {
                let row = &f.menu.options[i];
                if group != row.group {
                    group = &row.group;
                    section = if group.is_empty() {
                        list.clone()
                    } else {
                        let g = doc.create_element("div")?;
                        g.set_attribute("role", "group")?;
                        g.set_attribute("aria-label", group)?;
                        list.append_child(&g)?;
                        g
                    };
                }
                let option = doc.create_element("div")?;
                option.set_id(&row_id(i));
                option.set_attribute("role", "option")?;
                option.set_attribute(
                    "aria-selected",
                    if f.selected == Some(i) {
                        "true"
                    } else {
                        "false"
                    },
                )?;
                option
                    .set_attribute("aria-disabled", if row.disabled { "true" } else { "false" })?;
                option.set_attribute("aria-posinset", &(i + 1).to_string())?;
                option.set_attribute("aria-setsize", &f.menu.options.len().to_string())?;
                option.set_text_content(Some(&row.label));
                section.append_child(&option)?;
            }
        }
        if let Some(i) = now.cursor {
            list.remove_attribute("hidden")?;
            canvas.set_attribute("aria-activedescendant", &row_id(i))?;
        } else {
            list.set_attribute("hidden", "")?;
            canvas.remove_attribute("aria-activedescendant")?;
        }
        self.last = Some(now);
        Ok(())
    }
}
