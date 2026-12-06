//! The language selector on the conference form (STATUS P16).
//!
//! The conference type declares `field_language` as plain text
//! (`demo/config/item_type.conference.yml`), so the kernel's form builder gives
//! the edit form a free text box for it, where "Italian", "IT" and "it " are
//! three different languages to the language filter, the badge and the
//! translation queue. [`tap_form_alter`](crate::tap_form_alter) turns that box
//! into a `<select>` of language codes, each labelled in its own language, with
//! the conference's language chosen.
//!
//! A conference with no language yet, a new one on the add form, gets the
//! selector with nothing chosen: the kernel's "- Select -", which posts an empty
//! value, so [`tap_item_presave`](crate::tap_item_presave) detects the language
//! from the title and description as it does for a conference created any other
//! way. Choosing a language there overrides the detection.
//!
//! It writes `field_language`, the field every part of Ritrovo reads a
//! conference's language from (the importer, the badge, the language filter,
//! the translation queue). The kernel's translation model reads the item's own
//! `language` column instead (`crates/kernel/src/routes/admin_translation.rs:403`
//! refuses a translation into it), and no form can change that column: the
//! kernel's item update carries no language (`UpdateItem`,
//! `crates/kernel/src/models/item.rs:164-188`), so neither a form field nor a
//! presave tap reaches it (FRICTION.md, `G-ITEM-LANGUAGE-HAS-NO-UPDATE-PATH`).
//!
//! The kernel renders the select itself (`templates/form/select.html`) and the
//! form posts it like any other input, so it works without JavaScript. The
//! element keeps its name, so the kernel's saved form state, taken after this
//! tap, lists it, and the submission writes it as it wrote the text box.

use serde_json::{Value, json};

/// The field this alters.
pub const FIELD: &str = "field_language";

/// The languages offered, by code, in the order they are listed: the site's
/// two languages first, then the other languages the importer's feed and the
/// detector produce (`crate::detect`).
pub const OFFERED: &[&str] = &["en", "it", "de", "fr", "es", "pt"];

/// Whether `form_id` is a conference form this tap alters: the kernel's add
/// and edit forms for the `conference` type (`crates/kernel/src/content/form.rs`,
/// `item_add_{type}` and `item_edit_{type}`).
pub fn is_conference_form(form_id: &str) -> bool {
    form_id == "item_edit_conference" || form_id == "item_add_conference"
}

/// The language a stored value names, as a lower-case code: a plain string,
/// or the `{ "value": ... }` object some text widgets store.
fn code_of(value: &Value) -> Option<String> {
    value
        .get("value")
        .unwrap_or(value)
        .as_str()
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
}

/// The `<select>` options, `(code, label)`: [`OFFERED`], and the current value
/// too when it is a language the list does not name, so saving the form never
/// changes a conference's language that nobody touched.
pub fn options(current: Option<&str>) -> Vec<(String, String)> {
    let mut options: Vec<(String, String)> = OFFERED
        .iter()
        .map(|code| ((*code).to_string(), label(code)))
        .collect();
    if let Some(code) = current
        && !OFFERED.contains(&code)
    {
        options.push((code.to_string(), label(code)));
    }
    options
}

/// `Italiano (it)`: the language's own name and its code.
fn label(code: &str) -> String {
    format!("{} ({code})", crate::endonym(code))
}

/// Replace the `field_language` text box in `elements` with the selector, in
/// place. `true` if there was one to replace.
fn replace_in(elements: &mut serde_json::Map<String, Value>) -> bool {
    if let Some(element) = elements.get_mut(FIELD) {
        let current = element.get("default_value").and_then(code_of);
        let mut select = json!({
            "type": "select",
            "options": options(current.as_deref()),
            "multiple": false,
            // The labels are languages' own names, not English words for the
            // interface translation to change.
            "data_options": true,
            "description": "The language the conference is held in. It decides the \
                            language badge, the language filter and which language \
                            the translation queue offers it in.",
        });
        let description = if current.is_some() {
            select["description"].clone()
        } else {
            json!(format!(
                "{} Left on \u{201c}- Select -\u{201d}, it is detected from the title \
                 and description when the conference is saved.",
                select["description"].as_str().unwrap_or_default()
            ))
        };
        select["description"] = description;
        for key in ["title", "weight", "disabled", "attributes"] {
            if let Some(value) = element.get(key) {
                select[key] = value.clone();
            }
        }
        match current {
            // A conference that has a language keeps one: required, so the
            // kernel's "- Select -", which would post an empty value, is not
            // offered (`templates/form/select.html` draws it only for a select
            // that is not required).
            Some(code) => {
                select["default_value"] = json!(code);
                select["required"] = json!(true);
            }
            // A conference with none yet is left to detection: not required, so
            // "- Select -" is offered and chosen, and posts the empty value that
            // `tap_item_presave` reads as "detect it".
            None => {
                select["default_value"] = json!("");
                select["required"] = json!(false);
            }
        }
        *element = select;
        return true;
    }
    // A field inside a wrapper (a `visible_when` group, a fieldset).
    elements.values_mut().any(|element| {
        element
            .get_mut("children")
            .and_then(Value::as_object_mut)
            .is_some_and(replace_in)
    })
}

/// The form with the language selector in place of the text box, or the form
/// as it was when it is not a conference form or has no language field (one a
/// viewer may not edit is not rendered at all).
pub fn alter(mut form: Value) -> Value {
    let form_id = form
        .get("form_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !is_conference_form(form_id) {
        return form;
    }
    if let Some(elements) = form.get_mut("elements").and_then(Value::as_object_mut) {
        replace_in(elements);
    }
    form
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn edit_form(language: Value) -> Value {
        json!({
            "form_id": "item_edit_conference",
            "elements": {
                "title": { "type": "textfield", "title": "Title", "weight": -10 },
                "field_language": {
                    "type": "textfield",
                    "title": "Language",
                    "weight": 9,
                    "default_value": language,
                },
            },
        })
    }

    #[test]
    fn the_text_box_becomes_a_select_with_the_conference_s_language_chosen() {
        let form = alter(edit_form(json!("IT ")));
        let element = &form["elements"]["field_language"];
        assert_eq!(element["type"], "select");
        assert_eq!(element["default_value"], "it");
        assert_eq!(element["title"], "Language");
        assert_eq!(element["weight"], 9);
        assert_eq!(element["required"], true);
        assert_eq!(element["options"][1], json!(["it", "Italiano (it)"]));
        assert_eq!(form["elements"]["title"]["type"], "textfield");
    }

    #[test]
    fn a_language_the_list_does_not_name_is_kept_as_an_option() {
        let form = alter(edit_form(json!({ "value": "ja" })));
        let element = &form["elements"]["field_language"];
        assert_eq!(element["default_value"], "ja");
        assert_eq!(
            element["options"].as_array().unwrap().last().unwrap(),
            &json!(["ja", "JA (ja)"])
        );
    }

    #[test]
    fn a_new_conference_is_left_to_detection() {
        let mut form = edit_form(Value::Null);
        form["form_id"] = json!("item_add_conference");
        form["elements"]["field_language"]
            .as_object_mut()
            .unwrap()
            .remove("default_value");
        let form = alter(form);
        let element = &form["elements"]["field_language"];
        assert_eq!(element["type"], "select");
        // Nothing chosen and not required: the kernel offers "- Select -",
        // which posts an empty value, and presave detects the language.
        assert_eq!(element["default_value"], "");
        assert_eq!(element["required"], false);
        assert!(
            element["description"]
                .as_str()
                .unwrap()
                .contains("detected from the title"),
            "{element}"
        );
    }

    #[test]
    fn a_field_inside_a_wrapper_is_found() {
        let form = json!({
            "form_id": "item_edit_conference",
            "elements": {
                "field_language--when": {
                    "type": "container",
                    "children": {
                        "field_language": { "type": "textfield", "default_value": "de" },
                    },
                },
            },
        });
        let form = alter(form);
        let element = &form["elements"]["field_language--when"]["children"]["field_language"];
        assert_eq!(element["type"], "select");
        assert_eq!(element["default_value"], "de");
    }

    #[test]
    fn another_form_is_left_alone() {
        let mut form = edit_form(json!("it"));
        form["form_id"] = json!("item_edit_speaker");
        assert_eq!(alter(form.clone()), form);
    }

    #[test]
    fn a_form_without_the_field_is_left_alone() {
        let form = json!({ "form_id": "item_edit_conference", "elements": { "title": {} } });
        assert_eq!(alter(form.clone()), form);
    }
}
