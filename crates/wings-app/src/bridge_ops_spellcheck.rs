//! Host handler for the guest's `spellcheckDictionary(op, word)` bridge call.
//!
//! Adds or removes one word in the custom dictionary kept in the app config directory and
//! answers with a plain boolean. Anything refused (unknown op, unusable word, no config
//! directory, isolation guard, write error) answers `false`.

use std::path::Path;

use serde_json::Value;
use wings_platform::{app_log::config_dir, spellcheck};

/// Bridge method served by [`try_handle`].
pub(crate) const METHOD: &str = "spellcheckDictionary";

type DictionaryOp = fn(&Path, &str) -> Result<bool, String>;

fn dictionary_op(op: &str) -> Option<DictionaryOp> {
    match op {
        "add" => Some(spellcheck::add_custom_word),
        "remove" => Some(spellcheck::remove_custom_word),
        _ => None,
    }
}

fn run(args: &[Value], run_op: impl FnOnce(DictionaryOp, &str) -> Option<bool>) -> bool {
    let arg = |i: usize| args.get(i).and_then(Value::as_str);
    let op = arg(0).and_then(dictionary_op);
    let word = arg(1).and_then(spellcheck::normalize_dictionary_word);
    op.zip(word)
        .and_then(|(op, word)| run_op(op, &word))
        .unwrap_or(false)
}

/// Serves [`METHOD`]; returns `None` for every other bridge method.
pub(crate) fn try_handle(method: &str, args: &[Value]) -> Option<Value> {
    (method == METHOD).then(|| {
        Value::Bool(run(args, |op, word| {
            if spellcheck::real_spellcheck_denied() {
                return None;
            }
            op(&config_dir()?, word).ok()
        }))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn seen(args: &[Value]) -> (bool, Option<(bool, String)>) {
        let mut hit = None;
        let out = run(args, |op, word| {
            let is_add = std::ptr::fn_addr_eq(op, spellcheck::add_custom_word as DictionaryOp);
            hit = Some((is_add, word.to_owned()));
            Some(true)
        });
        (out, hit)
    }

    #[test]
    fn bridge_ops_spellcheck_routes_ops_with_a_normalized_word() {
        let add = seen(&[json!("add"), json!(" Wings ")]);
        assert_eq!(add, (true, Some((true, "Wings".into()))));
        let remove = seen(&[json!("remove"), json!("Wings")]);
        assert_eq!(remove, (true, Some((false, "Wings".into()))));
        assert!(!run(&[json!("add"), json!("Wings")], |_, _| None));
    }

    #[test]
    fn bridge_ops_spellcheck_refuses_bad_requests_before_touching_the_dictionary() {
        for args in [
            vec![],
            vec![json!("add")],
            vec![json!("constructor"), json!("word")],
            vec![json!("ADD"), json!("word")],
            vec![json!(["add"]), json!("word")],
            vec![json!("add"), json!("two words")],
            vec![json!("add"), json!("../etc/passwd")],
            vec![json!("add"), json!(7)],
            vec![json!("remove"), Value::Null],
        ] {
            assert_eq!(seen(&args), (false, None), "{args:?}");
        }
    }

    #[test]
    fn bridge_ops_spellcheck_answers_false_under_isolation_and_ignores_other_methods() {
        crate::install_test_guards();
        let args = [json!("add"), json!("wings")];
        assert_eq!(try_handle(METHOD, &args), Some(json!(false)));
        assert_eq!(try_handle("getVersion", &args), None);
    }
}
