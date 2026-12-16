//! Settings. They live in the same UserDefaults keys and Keychain items as the
//! Swift versions (1.2 and 1.3), so upgrading keeps every VPS and token.

use objc2::{AnyThread, rc::Retained};
use objc2_foundation::{NSData, NSNumber, NSString, NSUserDefaults, NSUUID, ns_string};
use security_framework::passwords;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

const DOMAIN: &str = "com.vpsmonitor.app";
const KEYCHAIN_SERVICE: &str = "com.vpsmonitor.credentials.v3";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub configuration: Config,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    #[serde(rename = "coolifyURL")]
    pub coolify_url: String,
    #[serde(rename = "sshHost")]
    pub host: String,
    #[serde(rename = "sshUser")]
    pub user: String,
    #[serde(rename = "sshPort")]
    pub port: String,
    #[serde(rename = "sshKeyPath")]
    pub key_path: String,
    #[serde(rename = "sshTerminal")]
    pub terminal: String,
    /// Keys written by other versions, kept as they are.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            coolify_url: String::new(),
            host: String::new(),
            user: "root".into(),
            port: "22".into(),
            key_path: "~/.ssh/id_ed25519".into(),
            terminal: "appleTerminal".into(),
            extra: Map::new(),
        }
    }
}

impl Profile {
    pub fn new(name: &str) -> Self {
        Profile { id: NSUUID::new().UUIDString().to_string(), name: name.into(), configuration: Config::default() }
    }

    pub fn display_name(&self) -> &str {
        match (self.name.trim(), self.configuration.host.trim()) {
            ("", "") => "VPS sin nombre",
            ("", host) => host,
            (name, _) => name,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Preferences {
    /// Seconds between checks while the menu is closed.
    pub interval: f64,
    pub notifications: bool,
    pub cpu_limit: f64,
    pub memory_limit: f64,
    pub disk_limit: f64,
}

pub const INTERVALS: [(f64, &str); 4] = [(10.0, "10 segundos"), (30.0, "30 segundos"), (60.0, "1 minuto"), (300.0, "5 minutos")];

impl Default for Preferences {
    fn default() -> Self {
        Preferences { interval: 30.0, notifications: true, cpu_limit: 90.0, memory_limit: 90.0, disk_limit: 85.0 }
    }
}

fn defaults() -> Retained<NSUserDefaults> {
    // Inside the .app the standard defaults already are this domain.
    NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&NSString::from_str(DOMAIN)))
        .unwrap_or_else(NSUserDefaults::standardUserDefaults)
}

pub fn load_profiles() -> Vec<Profile> {
    defaults()
        .dataForKey(ns_string!("vpsProfiles"))
        .and_then(|data| serde_json::from_slice(&data.to_vec()).ok())
        .unwrap_or_default()
}

pub fn save_profiles(profiles: &[Profile]) {
    let json = serde_json::to_vec(profiles).expect("profiles are plain data");
    unsafe { defaults().setObject_forKey(Some(&NSData::with_bytes(&json)), ns_string!("vpsProfiles")) };
}

pub fn load_preferences() -> Preferences {
    let store = defaults();
    let number = |key: &str| {
        store.objectForKey(&NSString::from_str(key)).and_then(|v| v.downcast::<NSNumber>().ok()).map(|n| n.doubleValue())
    };
    let limit = |key, fallback| number(key).filter(|v| (50.0..=100.0).contains(v)).unwrap_or(fallback);
    let fallback = Preferences::default();
    Preferences {
        interval: number("refreshInterval").filter(|v| INTERVALS.iter().any(|(i, _)| i == v)).unwrap_or(fallback.interval),
        notifications: number("notificationsEnabled").map_or(fallback.notifications, |v| v != 0.0),
        cpu_limit: limit("cpuAlertThreshold", fallback.cpu_limit),
        memory_limit: limit("memoryAlertThreshold", fallback.memory_limit),
        disk_limit: limit("diskAlertThreshold", fallback.disk_limit),
    }
}

pub fn save_preferences(preferences: &Preferences) {
    let store = defaults();
    store.setDouble_forKey(preferences.interval, ns_string!("refreshInterval"));
    store.setBool_forKey(preferences.notifications, ns_string!("notificationsEnabled"));
}

fn account(profile_id: &str) -> String {
    format!("coolify-token-{}", profile_id.to_lowercase())
}

/// May block on a macOS permission prompt after the app is rebuilt: call it off the main thread.
pub fn load_token(profile_id: &str) -> Option<String> {
    let bytes = passwords::get_generic_password(KEYCHAIN_SERVICE, &account(profile_id)).ok()?;
    String::from_utf8(bytes).ok()
}

pub fn save_token(profile_id: &str, token: &str) -> Result<(), String> {
    // Replace instead of update: the old item may belong to a previous build's signature.
    delete_token(profile_id);
    if token.is_empty() {
        return Ok(());
    }
    passwords::set_generic_password(KEYCHAIN_SERVICE, &account(profile_id), token.as_bytes()).map_err(|e| e.to_string())
}

pub fn delete_token(profile_id: &str) {
    let _ = passwords::delete_generic_password(KEYCHAIN_SERVICE, &account(profile_id));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_from_swift_versions_round_trip() {
        let json = r#"[{"id":"FCAA","name":"Personal","configuration":{"coolifyURL":"https://c.example.com",
            "sshHost":"h","sshUser":"root","sshPort":"2222","sshKeyPath":"~/k","sshTerminal":"warp",
            "customTerminalExecutable":"","customTerminalArguments":"x","refreshInterval":60}}]"#;
        let profiles: Vec<Profile> = serde_json::from_str(json).unwrap();
        assert_eq!(profiles[0].configuration.port, "2222");
        assert_eq!(profiles[0].configuration.terminal, "warp");
        let before: Value = serde_json::from_str(json).unwrap();
        assert_eq!(serde_json::to_value(&profiles).unwrap(), before);
    }

    #[test]
    fn missing_keys_use_defaults() {
        let profile: Profile = serde_json::from_str(r#"{"id":"1","name":" ","configuration":{"sshHost":"h"}}"#).unwrap();
        assert_eq!(profile.configuration.user, "root");
        assert_eq!(profile.display_name(), "h");
    }
}
