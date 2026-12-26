//! The language selector on the conference form (STATUS P16).
//!
//! The conference type declares `field_language` as a list of languages
//! (`demo/config/item_type.conference.yml`), so the kernel's form builder draws
//! a `<select>` of them, each labelled in its own language, and refuses a code
//! the list does not name. [`tap_form_alter`](crate::tap_form_alter) fits that
//! select to the conference in the form:
//!
//! - A conference that has a language keeps one: its language is chosen, and the
//!   kernel's "- Select -", which would post an empty value, is not offered.
//! - A language the list does not name (one stored before the list named every
//!   language the feed uses) is offered as well, so saving the form never changes a language that
//!   nobody touched.
//! - A conference with no language yet, a new one on the add form, starts on
//!   "- Select -", which posts an empty value, so
//!   [`tap_item_presave`](crate::tap_item_presave) detects the language from the
//!   title and description as it does for a conference created any other way.
//!   Choosing a language there overrides the detection.
//!
//! Until Trovato 0.108 the field was plain text and this tap put the select in
//! its place. The kernel now keeps the type of every element it built
//! (`crates/kernel/src/form/alter_guard.rs`), so the select comes from the
//! field's own type instead.
//!
//! It writes `field_language`, the field every part of Ritrovo reads a
//! conference's language from (the importer, the badge, the language filter,
//! the translation queue). The kernel's translation model reads the item's own
//! `language` column instead, and no form can change that column (FRICTION.md,
//! `G-ITEM-LANGUAGE-HAS-NO-UPDATE-PATH`).

use serde_json::{Value, json};

/// The field this alters.
pub const FIELD: &str = "field_language";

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

/// The label of a language the type's list does not name: `JA (ja)`.
fn label(code: &str) -> String {
    format!("{} ({code})", crate::endonym(code))
}

/// Fit the `field_language` select in `elements` to the conference. `true` if
/// there was one.
fn fit_in(elements: &mut serde_json::Map<String, Value>) -> bool {
    if let Some(element) = elements.get_mut(FIELD) {
        // Not a select: a site whose type still declares the field as text.
        // The kernel would put any other type back, so there is nothing to fit.
        if element.get("type").and_then(Value::as_str) != Some("select") {
            return false;
        }
        let current = element.get("default_value").and_then(code_of);
        let description = "The language the conference is held in. It decides the \
                           language badge, the language filter and which language \
                           the translation queue offers it in.";
        // The labels are languages' own names, not English words for the
        // interface translation to change.
        element["data_options"] = json!(true);
        match current {
            // Required, so the kernel's "- Select -", which would post an empty
            // value, is not offered (`templates/form/select.html` draws it only
            // for a select that is not required).
            Some(code) => {
                if let Some(options) = element.get_mut("options").and_then(Value::as_array_mut)
                    && !options.iter().any(|option| option[0] == code.as_str())
                {
                    options.push(json!([code, label(&code)]));
                }
                element["description"] = json!(description);
                element["default_value"] = json!(code);
                element["required"] = json!(true);
            }
            // Not required, so "- Select -" is offered and chosen, and posts the
            // empty value that `tap_item_presave` reads as "detect it".
            None => {
                element["description"] = json!(format!(
                    "{description} Left on \u{201c}- Select -\u{201d}, it is detected from \
                     the title and description when the conference is saved."
                ));
                element["default_value"] = json!("");
                element["required"] = json!(false);
            }
        }
        return true;
    }
    // A field inside a wrapper (a `visible_when` group, a fieldset).
    elements.values_mut().any(|element| {
        element
            .get_mut("children")
            .and_then(Value::as_object_mut)
            .is_some_and(fit_in)
    })
}

/// The form with its language selector fitted to the conference, or the form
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
        fit_in(elements);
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
                    "type": "select",
                    "options": [["en", "English (en)"], ["it", "Italiano (it)"]],
                    "multiple": false,
                    "title": "Language",
                    "weight": 9,
                    "default_value": language,
                },
            },
        })
    }

    #[test]
    fn the_select_has_the_conference_s_language_chosen_and_offers_no_empty_choice() {
        let form = alter(edit_form(json!("IT ")));
        let element = &form["elements"]["field_language"];
        assert_eq!(element["type"], "select");
        assert_eq!(element["default_value"], "it");
        assert_eq!(element["title"], "Language");
        assert_eq!(element["weight"], 9);
        assert_eq!(element["required"], true);
        assert_eq!(
            element["options"],
            json!([["en", "English (en)"], ["it", "Italiano (it)"]])
        );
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
                        "field_language": {
                            "type": "select", "options": [], "default_value": "de"
                        },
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
    fn a_text_box_is_left_alone() {
        let mut form = edit_form(json!("it"));
        form["elements"]["field_language"] = json!({ "type": "textfield", "default_value": "it" });
        assert_eq!(alter(form.clone()), form);
    }

    /// The declaration of the field called `name`, wherever the type nests it.
    fn find_field<'a>(value: &'a Value, name: &str) -> Option<&'a Value> {
        if value.get("field_name").and_then(Value::as_str) == Some(name) {
            return Some(value);
        }
        match value {
            Value::Object(map) => map.values().find_map(|v| find_field(v, name)),
            Value::Array(list) => list.iter().find_map(|v| find_field(v, name)),
            _ => None,
        }
    }

    /// The kernel refuses a save whose language the type does not name, so a
    /// language detection writes has to be one it does.
    #[test]
    fn the_type_names_every_language_detection_can_write() {
        let conference: Value = serde_yml::from_str(include_str!(
            "../../../demo/config/item_type.conference.yml"
        ))
        .unwrap();
        let named = find_field(&conference, "field_language")
            .and_then(|field| field.pointer("/settings/allowed_values"))
            .and_then(Value::as_array)
            .unwrap_or_else(|| panic!("field_language names no allowed_values"));
        let mut languages = crate::detect::DETECTED.to_vec();
        languages.push(crate::DEFAULT_LANGUAGE);
        for code in languages {
            let entry = json!({ "key": code, "label": label(code) });
            assert!(named.contains(&entry), "{entry} is not in {named:?}");
        }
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
