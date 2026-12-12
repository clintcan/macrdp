//! Match the controller's language for the server's local notification.
//! Resolve at delivery time so a menu change never needs a server restart.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Language {
    English,
    Simplified,
    Traditional,
    Japanese,
}

fn resolve(choice: &str, preferred: impl IntoIterator<Item = impl AsRef<str>>) -> Language {
    use Language::*;
    match choice {
        "en" => English,
        "zh-Hans" => Simplified,
        "zh-Hant" => Traditional,
        "ja" => Japanese,
        _ => preferred
            .into_iter()
            .find_map(|tag| {
                let tag = tag.as_ref().to_ascii_lowercase();
                let mut parts = tag.split(['-', '_']);
                match parts.next()? {
                    "en" => Some(English),
                    "ja" => Some(Japanese),
                    "zh" if parts.clone().any(|p| p == "hans") => Some(Simplified),
                    "zh" if parts.any(|p| matches!(p, "hant" | "hk" | "tw" | "mo")) => {
                        Some(Traditional)
                    }
                    "zh" => Some(Simplified),
                    _ => None,
                }
            })
            .unwrap_or(English),
    }
}

#[cfg(target_os = "macos")]
fn current() -> Language {
    use core_foundation::{
        array::{CFArray, CFArrayRef},
        base::{CFType, CFTypeRef, TCFType},
        bundle::{CFBundleGetIdentifier, CFBundleGetMainBundle},
        string::{CFString, CFStringRef},
    };

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFPreferencesCopyAppValue(key: CFStringRef, application_id: CFStringRef) -> CFTypeRef;
        fn CFLocaleCopyPreferredLanguages() -> CFArrayRef;
    }

    // SAFETY: Core Foundation owns the bundle and its identifier. Both can
    // be absent for an unbundled invocation. Copy functions return owned
    // objects, and the preference's type is checked before reading it.
    unsafe {
        let bundle = CFBundleGetMainBundle();
        let mut server = "com.clintcan.macrdp".to_owned();
        if !bundle.is_null() {
            let id = CFBundleGetIdentifier(bundle);
            if !id.is_null() {
                server = CFString::wrap_under_get_rule(id).to_string();
            }
        }
        let controller = CFString::new(&format!("{server}.controller"));
        let key = CFString::from_static_string("interfaceLanguage");
        let value =
            CFPreferencesCopyAppValue(key.as_concrete_TypeRef(), controller.as_concrete_TypeRef());
        let choice = (!value.is_null())
            .then(|| CFType::wrap_under_create_rule(value).downcast_into::<CFString>())
            .flatten()
            .map(|s| s.to_string())
            .unwrap_or_default();

        // CFLocale supplies the user's ordered AppleLanguages as CFStrings.
        let languages = CFLocaleCopyPreferredLanguages();
        let preferred =
            (!languages.is_null()).then(|| CFArray::<CFString>::wrap_under_create_rule(languages));
        resolve(
            &choice,
            preferred
                .iter()
                .flat_map(|a| a.iter())
                .map(|s| s.to_string()),
        )
    }
}

// Only fixed scripts can reach osascript. Never insert a preference or locale.
#[cfg(target_os = "macos")]
pub fn unlock_alert_script() -> &'static str {
    match current() {
        Language::English => {
            r#"display notification "Auto-unlock stopped after repeated failures. You may need to unlock this Mac manually." with title "macrdp" sound name "Basso""#
        }
        Language::Simplified => {
            r#"display notification "多次尝试失败，已停止自动解锁。你可能需要手动解锁这台 Mac。" with title "macrdp" sound name "Basso""#
        }
        Language::Traditional => {
            r#"display notification "多次嘗試失敗，已停止自動解鎖。你可能需要手動解鎖這部 Mac。" with title "macrdp" sound name "Basso""#
        }
        Language::Japanese => {
            r#"display notification "複数回失敗したため自動ロック解除を停止しました。この Mac を手動でロック解除する必要があります。" with title "macrdp" sound name "Basso""#
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{resolve, Language::*};

    #[test]
    fn explicit_controller_setting_takes_precedence() {
        assert_eq!(resolve("en", ["ja"]), English);
        assert_eq!(resolve("zh-Hans", ["zh-Hant"]), Simplified);
        assert_eq!(resolve("zh-Hant", ["en"]), Traditional);
        assert_eq!(resolve("ja", ["en"]), Japanese);
    }

    #[test]
    fn system_and_invalid_settings_follow_supported_languages_in_order() {
        assert_eq!(resolve("", ["fr", "zh_HK", "en"]), Traditional);
        assert_eq!(resolve("invalid", ["ja-JP"]), Japanese);
        assert_eq!(resolve("system", ["zh-Hans-TW"]), Simplified);
        assert_eq!(resolve("system", ["zh-Hant-CN"]), Traditional);
        assert_eq!(resolve("system", ["de", "fr"]), English);
    }
}
