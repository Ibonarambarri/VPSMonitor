//! Read-only Coolify client. Requests go through the system's curl, which keeps the
//! HTTP and TLS stack out of this process; the token travels over stdin, never as an argument.

use crate::alerts::Health;
use serde::{Deserialize, de::DeserializeOwned};
use std::collections::HashMap;
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Projects and environments rarely change, so they are not requested on every check.
const LAYOUT_LIFETIME: Duration = Duration::from_secs(10 * 60);
const SEPARATOR: u8 = 0x1e;

#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    pub name: String,
    /// Dashboard page.
    pub url: String,
    pub resources: Vec<Resource>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Resource {
    pub id: String,
    pub name: String,
    pub status: String,
    pub url: Option<String>,
}

impl Project {
    pub fn health(&self) -> Health {
        self.resources.iter().map(Resource::health).max().unwrap_or(Health::Unknown)
    }

    pub fn running(&self) -> usize {
        self.resources.iter().filter(|r| r.health() == Health::Healthy).count()
    }
}

impl Resource {
    pub fn health(&self) -> Health {
        let has = |words: &[&str]| words.iter().any(|w| self.status.contains(w));
        if has(&["stop", "exit", "fail", "unhealthy"]) {
            Health::Critical
        } else if has(&["degraded", "starting", "restart"]) {
            Health::Warning
        } else if has(&["running", "healthy"]) {
            Health::Healthy
        } else {
            Health::Unknown
        }
    }

    pub fn status_text(&self) -> &str {
        match self.status.as_str() {
            s if s.contains("exit") || s.contains("stop") => "parado",
            s if s.contains("unhealthy") => "no supera el healthcheck",
            s if s.contains("degraded") => "degradado",
            s if s.contains("restart") => "reiniciándose",
            s if s.contains("starting") => "arrancando",
            s if s.contains("running") || s.contains("healthy") => "en marcha",
            "" | "unknown" => "estado desconocido",
            other => other,
        }
    }
}

#[derive(Deserialize)]
struct ApiResource {
    uuid: String,
    name: Option<String>,
    status: Option<String>,
    fqdn: Option<String>,
    environment_id: Option<i64>,
}

#[derive(Deserialize)]
struct ApiProject {
    uuid: String,
    name: Option<String>,
    #[serde(default)]
    environments: Vec<ApiEnvironment>,
}

#[derive(Deserialize)]
struct ApiEnvironment {
    id: i64,
}

pub struct Client {
    /// Without the trailing `/api/v1`.
    base: String,
    token: String,
    projects: Vec<ApiProject>,
    projects_loaded: Option<Instant>,
}

impl Client {
    pub fn new(url: &str, token: &str) -> Result<Client, String> {
        let base = url.trim().trim_end_matches('/').trim_end_matches("/api/v1").trim_end_matches('/');
        let host = base.strip_prefix("https://").or(base.strip_prefix("http://")).unwrap_or("");
        if host.is_empty() || base.contains(|c: char| c.is_whitespace() || c.is_control()) {
            return Err("La URL de Coolify no es válida.".into());
        }
        let token = token.trim();
        if token.is_empty() {
            return Err("Falta el token de lectura de Coolify.".into());
        }
        if token.contains(char::is_control) {
            return Err("El token de Coolify no es válido.".into());
        }
        Ok(Client { base: base.into(), token: token.into(), projects: Vec::new(), projects_loaded: None })
    }

    pub fn fetch(&mut self) -> Result<Vec<Project>, String> {
        let paths = ["applications", "services", "databases"].map(String::from);
        let lists: Vec<Vec<ApiResource>> = self.get(&paths)?;
        let resources: Vec<ApiResource> = lists.into_iter().flatten().collect();

        if self.projects_loaded.is_none_or(|t| t.elapsed() >= LAYOUT_LIFETIME) || self.has_new_environment(&resources) {
            let summaries = self.get::<Vec<ApiProject>>(&["projects".into()])?.pop().unwrap_or_default();
            let paths: Vec<String> = summaries.iter().map(|p| format!("projects/{}", p.uuid)).collect();
            self.projects = if paths.is_empty() { Vec::new() } else { self.get(&paths)? };
            self.projects_loaded = Some(Instant::now());
            // An environment this token cannot see must not trigger a reload on every check.
            let orphans: Vec<ApiEnvironment> =
                resources.iter().filter_map(|r| r.environment_id).filter(|id| !self.knows(*id)).map(|id| ApiEnvironment { id }).collect();
            if !orphans.is_empty() {
                self.projects.push(ApiProject { uuid: String::new(), name: Some("Otros".into()), environments: orphans });
            }
        }
        Ok(group(&self.base, &self.projects, resources))
    }

    fn knows(&self, environment: i64) -> bool {
        self.projects.iter().any(|p| p.environments.iter().any(|e| e.id == environment))
    }

    fn has_new_environment(&self, resources: &[ApiResource]) -> bool {
        resources.iter().filter_map(|r| r.environment_id).any(|id| !self.knows(id))
    }

    /// Gets several paths over a single connection.
    fn get<T: DeserializeOwned>(&self, paths: &[String]) -> Result<Vec<T>, String> {
        let escape = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        let mut config = format!("header = \"Authorization: Bearer {}\"\nheader = \"Accept: application/json\"\n", escape(&self.token));
        for path in paths {
            config += &format!("url = \"{}/api/v1/{}\"\n", escape(&self.base), escape(path));
        }
        let mut child = Command::new("/usr/bin/curl")
            .args(["-q", "--silent", "--show-error", "--fail-early", "--globoff", "--compressed", "--proto", "=http,https"])
            .args(["--max-time", "15", "--write-out", "\x1e%{http_code}\x1e", "--config", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        let written = child.stdin.take().unwrap().write_all(config.as_bytes());
        let output = child.wait_with_output().map_err(|e| e.to_string())?;
        if !output.status.success() || written.is_err() {
            let message = String::from_utf8_lossy(&output.stderr);
            return Err(message.trim().trim_start_matches("curl: ").to_string());
        }
        let parts: Vec<&[u8]> = output.stdout.split(|b| *b == SEPARATOR).collect();
        let (responses, _) = parts.as_chunks::<2>();
        if responses.len() != paths.len() {
            return Err("La respuesta de Coolify está incompleta.".into());
        }
        responses
            .iter()
            .map(|[body, code]| match std::str::from_utf8(code) {
                Ok(code) if code.starts_with('2') => {
                    serde_json::from_slice(body).map_err(|_| "La respuesta de Coolify no tiene el formato esperado.".to_string())
                }
                Ok("401" | "403") => Err("Coolify rechazó el token.".into()),
                code => Err(format!("Coolify respondió {}.", code.unwrap_or("algo inesperado"))),
            })
            .collect()
    }
}

/// Projects that have resources, sorted by name.
fn group(base: &str, projects: &[ApiProject], resources: Vec<ApiResource>) -> Vec<Project> {
    let mut by_environment: HashMap<i64, Vec<Resource>> = HashMap::new();
    for resource in resources {
        let Some(environment) = resource.environment_id else { continue };
        by_environment.entry(environment).or_default().push(Resource {
            name: resource.name.unwrap_or_else(|| resource.uuid.clone()),
            id: resource.uuid,
            status: resource.status.unwrap_or_default().to_lowercase(),
            url: resource.fqdn.as_deref().and_then(first_url),
        });
    }
    let mut result: Vec<Project> = projects
        .iter()
        .map(|project| {
            let mut resources: Vec<Resource> =
                project.environments.iter().filter_map(|e| by_environment.remove(&e.id)).flatten().collect();
            resources.sort_by_key(|r| r.name.to_lowercase());
            let url = if project.uuid.is_empty() { base.to_string() } else { format!("{base}/project/{}", project.uuid) };
            Project { name: project.name.clone().unwrap_or_else(|| "Proyecto".into()), url, resources }
        })
        .filter(|project| !project.resources.is_empty())
        .collect();
    result.sort_by_key(|p| p.name.to_lowercase());
    result
}

/// `fqdn` may hold several comma-separated domains.
fn first_url(fqdn: &str) -> Option<String> {
    let first = fqdn.split(',').next()?.trim();
    match first {
        "" => None,
        url if url.starts_with("https://") || url.starts_with("http://") => Some(url.into()),
        host if host.contains("://") => None,
        host => Some(format!("https://{host}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    /// Minimal HTTP server; returns its URL and the requested paths.
    fn serve(status: &'static str) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let log = Arc::new(Mutex::new(Vec::new()));
        let requests = log.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    let path = line.split(' ').nth(1).unwrap().to_string();
                    let mut authorized = false;
                    while line.trim() != "" {
                        line.clear();
                        reader.read_line(&mut line).unwrap();
                        authorized |= line.trim() == r#"Authorization: Bearer 1|se"cr\et"#;
                    }
                    assert!(authorized);
                    let body = match path.as_str() {
                        "/api/v1/applications" => {
                            r#"[{"uuid":"a","name":"web","status":"running:healthy","environment_id":7,"fqdn":"web.example.com,https://b.com","id":1},
                                {"uuid":"b","name":"API","status":"exited:unhealthy","environment_id":8,"fqdn":null}]"#
                        }
                        "/api/v1/databases" => r#"[{"uuid":"c","name":"db","status":"running","environment_id":99}]"#,
                        "/api/v1/services" => "[]",
                        "/api/v1/projects" => r#"[{"uuid":"p1","name":"Tienda"},{"uuid":"p2","name":"Vacío"}]"#,
                        "/api/v1/projects/p1" => r#"{"uuid":"p1","name":"Tienda","environments":[{"id":7,"name":"production"},{"id":8}]}"#,
                        "/api/v1/projects/p2" => r#"{"uuid":"p2","name":"Vacío","environments":[]}"#,
                        _ => "null",
                    };
                    requests.lock().unwrap().push(path);
                    write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
                }
            }
        });
        (url, log)
    }

    #[test]
    fn groups_resources_by_project_and_caches_the_layout() {
        let (url, log) = serve("200 OK");
        let mut client = Client::new(&format!("{url}/api/v1/"), r#"1|se"cr\et"#).unwrap();
        let projects = client.fetch().unwrap();
        assert_eq!(projects.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Otros", "Tienda"]);
        let shop = &projects[1];
        assert_eq!(shop.url, format!("{url}/project/p1"));
        assert_eq!(shop.resources.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["API", "web"]);
        assert_eq!(shop.resources[1].url.as_deref(), Some("https://web.example.com"));
        assert_eq!((shop.health(), shop.running()), (Health::Critical, 1));
        assert_eq!(log.lock().unwrap().len(), 6);
        assert_eq!(client.fetch().unwrap(), projects);
        assert_eq!(log.lock().unwrap().len(), 9, "the second check only asks for resources");
    }

    #[test]
    fn reports_errors() {
        let (url, _) = serve("401 Unauthorized");
        assert_eq!(Client::new(&url, r#"1|se"cr\et"#).unwrap().fetch().unwrap_err(), "Coolify rechazó el token.");
        assert!(Client::new("http://127.0.0.1:1", "t").unwrap().fetch().unwrap_err().contains("connect"));
        assert!(Client::new("file:///etc/passwd", "t").is_err());
        assert!(Client::new("https://c.example.com", "").is_err());
        assert!(Client::new("https://c.example.com", "a\nurl = x").is_err());
    }
}
