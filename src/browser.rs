//! Web browsers installed on this Mac, and opening pages in the one the user picked
//! (docs/design/native-aws.md §7). Pesto ships no default browser: the user chooses one.
use serde::{Deserialize, Serialize};
use std::ffi::{c_char, c_void, CStr};
use std::path::Path;

/// Firefox's bundle id, the one browser that gets the containers option.
pub const FIREFOX: &str = "org.mozilla.firefox";

/// An application that opens https links.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Browser {
    pub name: String,
    pub bundle_id: String,
}

/// The Firefox add-on that turns a link into a tab in a named container.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContainerAddon {
    /// Granted Containers, which Granted users already have.
    #[default]
    Granted,
    /// "Open external links in a container".
    OpenUrlInContainer,
}
impl ContainerAddon {
    pub fn label(self) -> &'static str {
        match self {
            Self::Granted => "Granted Containers",
            Self::OpenUrlInContainer => "Open external links in a container",
        }
    }
    fn scheme(self) -> &'static str {
        match self {
            Self::Granted => "ext+granted-containers:",
            Self::OpenUrlInContainer => "ext+container:",
        }
    }
}

/// `url` opened by `addon` in the Firefox container named `name`, which is created the first
/// time. The format is the one Granted sends: only the parameters are encoded, once.
/// `color` and `icon` (Granted's `granted_color` and `granted_icon`) are left out when empty,
/// and the add-on then picks them itself.
pub fn container_url(
    addon: ContainerAddon,
    name: &str,
    url: &str,
    color: &str,
    icon: &str,
) -> String {
    let mut link = format!(
        "{}name={}&url={}",
        addon.scheme(),
        encode(name),
        encode(url)
    );
    for (key, value) in [("color", color), ("icon", icon)] {
        if !value.is_empty() {
            link.push_str(&format!("&{key}={}", encode(value)));
        }
    }
    link
}
fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// `/usr/bin/open` arguments that open `url` in the app with `bundle_id`. `-u` makes `open`
/// treat it as a link even when its scheme (an add-on's `ext+…:`) is unknown to macOS.
pub fn open_args(bundle_id: &str, url: &str) -> Vec<String> {
    vec!["-b".into(), bundle_id.into(), "-u".into(), url.into()]
}
/// Opens `url` in the app with `bundle_id`, the browser chosen as `setting` in Settings.
/// The error never quotes `open`'s output, which would repeat the link and any sign-in
/// token in it.
pub fn open_in(
    bundle_id: &str,
    url: &str,
    setting: &str,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<String, String> {
    crate::backend::run_config_with_timeout(
        "/usr/bin/open",
        &open_args(bundle_id, url),
        None,
        cancel,
        Some(30),
        &crate::backend::AwsEnv::default(),
    )
    .map_err(|e| match e.as_str() {
        "cancelled" => e,
        _ => format!("Could not open {bundle_id}. Check that it is still installed, or pick another {setting} in Settings."),
    })
}

/// The browser Granted is set up with (`~/.granted/config`), to suggest the first time, and
/// whether it opens the console in Firefox containers. For `sso` approval pages Granted
/// uses only `CustomSSOBrowserPath`, never in a container; without it they open in the
/// system default, so there is nothing to suggest here.
pub fn granted_choice(config: &str, installed: &[Browser], sso: bool) -> Option<(String, bool)> {
    let value = |key: &str| {
        config.lines().find_map(|line| {
            let (k, v) = line.split_once('=')?;
            (k.trim() == key).then(|| v.trim().trim_matches('"').to_owned())
        })
    };
    let firefox =
        value("DefaultBrowser").is_some_and(|b| b.to_ascii_uppercase().contains("FIREFOX"));
    // The path is often a link or a Homebrew wrapper script; only an app bundle names an id.
    let path = value(if sso {
        "CustomSSOBrowserPath"
    } else {
        "CustomBrowserPath"
    });
    let from_path = path.filter(|p| !p.is_empty()).and_then(|path| {
        let path = std::fs::canonicalize(&path).unwrap_or_else(|_| path.into());
        let text = path.to_string_lossy();
        let app = &text[..text.find(".app/")? + 4];
        bundle_id(Path::new(app))
    });
    let id = from_path.or_else(|| (firefox && !sso).then(|| FIREFOX.to_owned()))?;
    installed.iter().find(|b| b.bundle_id == id)?;
    let containers = id == FIREFOX && firefox && !sso;
    Some((id, containers))
}

type CFRef = *const c_void;
const UTF8: u32 = 0x0800_0100; // kCFStringEncodingUTF8
/// kLSRolesViewer | kLSRolesEditor. Most browsers claim https links as viewers, but some
/// (Dia) register as editors, so asking for viewers alone misses them.
const ROLES: u32 = 2 | 4;

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFURLCreateWithBytes(a: CFRef, bytes: *const u8, len: isize, enc: u32, base: CFRef)
        -> CFRef;
    fn CFURLCreateFromFileSystemRepresentation(
        a: CFRef,
        p: *const u8,
        len: isize,
        dir: u8,
    ) -> CFRef;
    fn CFURLGetFileSystemRepresentation(url: CFRef, resolve: u8, buf: *mut u8, len: isize) -> u8;
    fn CFArrayGetCount(array: CFRef) -> isize;
    fn CFArrayGetValueAtIndex(array: CFRef, index: isize) -> CFRef;
    fn CFBundleCreate(a: CFRef, url: CFRef) -> CFRef;
    fn CFBundleGetIdentifier(bundle: CFRef) -> CFRef;
    fn CFStringGetCString(s: CFRef, buf: *mut c_char, len: isize, enc: u32) -> u8;
    fn CFRelease(object: CFRef);
}
#[link(name = "CoreServices", kind = "framework")]
extern "C" {
    fn LSCopyApplicationURLsForURL(url: CFRef, roles: u32) -> CFRef;
    fn LSCopyDefaultApplicationURLForURL(url: CFRef, roles: u32, error: *mut CFRef) -> CFRef;
}

/// A CoreFoundation object this code owns, released when dropped.
struct Owned(CFRef);
impl Owned {
    fn new(object: CFRef) -> Option<Self> {
        // Not `then_some`: it would build, then drop and release, a wrapper around null.
        if object.is_null() {
            None
        } else {
            Some(Self(object))
        }
    }
}
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) }
    }
}
fn https_url() -> Option<Owned> {
    let text = b"https://example.com";
    Owned::new(unsafe {
        CFURLCreateWithBytes(
            std::ptr::null(),
            text.as_ptr(),
            text.len() as isize,
            UTF8,
            std::ptr::null(),
        )
    })
}
fn file_path(url: CFRef) -> Option<String> {
    let mut buf = [0u8; 4096];
    let ok =
        unsafe { CFURLGetFileSystemRepresentation(url, 1, buf.as_mut_ptr(), buf.len() as isize) };
    if ok == 0 {
        return None;
    }
    let text = CStr::from_bytes_until_nul(&buf).ok()?;
    Some(text.to_string_lossy().into_owned())
}
/// The bundle id in the `Info.plist` of the app at `app`.
fn bundle_id(app: &Path) -> Option<String> {
    let path = app.as_os_str().as_encoded_bytes();
    let url = Owned::new(unsafe {
        CFURLCreateFromFileSystemRepresentation(
            std::ptr::null(),
            path.as_ptr(),
            path.len() as isize,
            1,
        )
    })?;
    let bundle = Owned::new(unsafe { CFBundleCreate(std::ptr::null(), url.0) })?;
    // Get rule: the string belongs to the bundle.
    let id = unsafe { CFBundleGetIdentifier(bundle.0) };
    if id.is_null() {
        return None;
    }
    let mut buf = [0 as c_char; 512];
    let ok = unsafe { CFStringGetCString(id, buf.as_mut_ptr(), buf.len() as isize, UTF8) };
    if ok == 0 {
        return None;
    }
    Some(
        unsafe { CStr::from_ptr(buf.as_ptr()) }
            .to_string_lossy()
            .into_owned(),
    )
}
fn browser_at(path: &str) -> Option<Browser> {
    let path = Path::new(path);
    Some(Browser {
        name: path.file_stem()?.to_string_lossy().into_owned(),
        bundle_id: bundle_id(path)?,
    })
}

/// Every app macOS would open an https link with, by name, and the bundle id of the
/// current system default.
pub fn installed() -> (Vec<Browser>, Option<String>) {
    let Some(url) = https_url() else {
        return (Vec::new(), None);
    };
    let mut browsers = Vec::new();
    if let Some(apps) = Owned::new(unsafe { LSCopyApplicationURLsForURL(url.0, ROLES) }) {
        for i in 0..unsafe { CFArrayGetCount(apps.0) } {
            let app = unsafe { CFArrayGetValueAtIndex(apps.0, i) };
            if let Some(browser) = file_path(app).as_deref().and_then(browser_at) {
                if !browsers
                    .iter()
                    .any(|b: &Browser| b.bundle_id == browser.bundle_id)
                {
                    browsers.push(browser);
                }
            }
        }
    }
    browsers.sort_by_cached_key(|b| b.name.to_lowercase());
    let default = Owned::new(unsafe {
        LSCopyDefaultApplicationURLForURL(url.0, ROLES, std::ptr::null_mut())
    })
    .and_then(|app| file_path(app.0))
    .as_deref()
    .and_then(browser_at)
    .map(|b| b.bundle_id);
    (browsers, default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_links_match_what_the_add_ons_parse() {
        let login = "https://signin.aws.amazon.com/federation?Action=login&SigninToken=a+b/c";
        assert_eq!(
            container_url(ContainerAddon::Granted, "prod", login, "", ""),
            "ext+granted-containers:name=prod&url=https%3A%2F%2Fsignin.aws.amazon.com%2Ffederation%3FAction%3Dlogin%26SigninToken%3Da%2Bb%2Fc"
        );
        assert_eq!(
            container_url(
                ContainerAddon::OpenUrlInContainer,
                "a&b",
                "https://x",
                "red",
                "pet"
            ),
            "ext+container:name=a%26b&url=https%3A%2F%2Fx&color=red&icon=pet"
        );
    }
    #[test]
    fn pages_open_in_the_chosen_app_even_for_add_on_links() {
        assert_eq!(
            open_args(FIREFOX, "ext+container:name=x"),
            ["-b", FIREFOX, "-u", "ext+container:name=x"]
        );
    }
    #[test]
    fn granteds_browser_is_suggested_only_when_installed() {
        let config = "DefaultBrowser = \"FIREFOX\"\nCustomBrowserPath = \"/nonexistent/Firefox.app/Contents/MacOS/firefox\"\n";
        assert_eq!(granted_choice(config, &[], false), None);
        assert_eq!(
            granted_choice("DefaultBrowser = \"CHROME\"\n", &[], false),
            None
        );
        // Homebrew's firefox is a script, so Granted's browser setting names the app.
        let firefox = Browser {
            name: "Firefox".into(),
            bundle_id: FIREFOX.into(),
        };
        let homebrew =
            "DefaultBrowser = \"FIREFOX\"\nCustomBrowserPath = \"/opt/homebrew/bin/firefox\"\n";
        assert_eq!(
            granted_choice(homebrew, std::slice::from_ref(&firefox), false),
            Some((FIREFOX.to_owned(), true))
        );
        // SSO pages: only Granted's SSO path counts; without it, the system default.
        let sso = format!("{homebrew}CustomSSOBrowserPath = \"\"\n");
        assert_eq!(
            granted_choice(&sso, std::slice::from_ref(&firefox), true),
            None
        );
        let safari = Browser {
            name: "Safari".into(),
            bundle_id: "com.apple.Safari".into(),
        };
        let sso = format!(
            "{homebrew}CustomSSOBrowserPath = \"/Applications/Safari.app/Contents/MacOS/Safari\"\n"
        );
        assert_eq!(
            granted_choice(&sso, &[firefox, safari], true),
            Some(("com.apple.Safari".to_owned(), false))
        );
    }
    #[test]
    fn browsers_are_found_with_their_bundle_ids() {
        let (browsers, default) = installed();
        // Safari ships with macOS and always opens https links.
        assert!(
            browsers.iter().any(|b| b.bundle_id == "com.apple.Safari"),
            "{browsers:?}"
        );
        let default = default.expect("a default browser");
        assert!(browsers.iter().any(|b| b.bundle_id == default));
        assert_eq!(
            bundle_id(Path::new("/Applications/Safari.app")).as_deref(),
            Some("com.apple.Safari")
        );
    }
}
