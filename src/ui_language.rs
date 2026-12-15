//! Read the controller preference at delivery time. macOS chooses the
//! localization for system prompts independently via InfoPlist.strings.

fn explicit_tag(choice: &str) -> Option<&str> {
    (!choice.is_empty()
        && choice != "system"
        && choice
            .split('-')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric())))
    .then_some(choice)
}

#[cfg(target_os = "macos")]
fn preference(server: &str) -> String {
    use core_foundation::{
        base::{CFType, CFTypeRef, TCFType},
        string::{CFString, CFStringRef},
    };
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFPreferencesCopyAppValue(key: CFStringRef, application_id: CFStringRef) -> CFTypeRef;
    }

    let controller = CFString::new(&format!("{server}.controller"));
    let key = CFString::from_static_string("interfaceLanguage");
    // SAFETY: Copy returns an owned value or null. Check its type before use.
    unsafe {
        let value =
            CFPreferencesCopyAppValue(key.as_concrete_TypeRef(), controller.as_concrete_TypeRef());
        (!value.is_null())
            .then(|| CFType::wrap_under_create_rule(value).downcast_into::<CFString>())
            .flatten()
            .map(|s| s.to_string())
            .unwrap_or_default()
    }
}

#[cfg(target_os = "macos")]
pub fn unlock_alert() -> String {
    use objc2_foundation::{NSBundle, NSString};

    // SAFETY: Foundation returns retained objects. Only a validated single
    // language tag can name a subdirectory of this app's resource folder.
    objc2::rc::autoreleasepool(|_| unsafe {
        let main = NSBundle::mainBundle();
        let id = main
            .bundleIdentifier()
            .map(|s| s.to_string())
            .unwrap_or_else(|| "com.clintcan.macrdp".to_owned());
        let choice = preference(&id);
        let key = NSString::from_str("AutoUnlockStopped");
        // An unbundled CLI has no resource files.
        let fallback = NSString::from_str("Auto-unlock stopped after repeated failures. You may need to unlock this Mac manually.");
        let Some(root) = main.resourcePath() else {
            return fallback.to_string();
        };
        let load = |tag: &str| {
            NSBundle::bundleWithPath(&NSString::from_str(&format!("{root}/{tag}.lproj")))
        };
        let english = load("en").map_or(fallback.clone(), |bundle| {
            bundle.localizedStringForKey_value_table(&key, Some(&fallback), None)
        });
        let selected = match explicit_tag(&choice) {
            Some(tag) => load(tag),
            None => Some(main),
        };
        selected.map_or_else(
            || english.to_string(),
            |bundle| {
                bundle
                    .localizedStringForKey_value_table(&key, Some(&english), None)
                    .to_string()
            },
        )
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn preference_is_a_single_language_tag() {
        for tag in ["fr", "pt-BR", "zh-Hant", "es-419"] {
            assert_eq!(super::explicit_tag(tag), Some(tag));
        }
        for tag in ["", "system", "../en", "/tmp", "en.lproj", "en-", "en\n"] {
            assert_eq!(super::explicit_tag(tag), None);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn unbundled_notification_has_an_english_fallback() {
        assert!(super::unlock_alert().starts_with("Auto-unlock stopped"));
    }
}
