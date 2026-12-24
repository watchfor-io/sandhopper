//! Which provider runs this sandbox, and what it calls it.

use crate::files::Files;
use crate::kernel;
use crate::text;
use crate::token;
use ring::digest;
use std::fmt::Write as _;

/// The provider's own words about this sandbox. Empty where it says nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Provider {
    /// Short name for the report: `e2b`, `daytona`, `modal`, `docker` …
    pub name: &'static str,
    /// The provider's id for this sandbox, good as a sandbox id of ours.
    pub id: String,
    /// Template, image or snapshot it was made from.
    pub template: String,
    /// Where it runs.
    pub region: String,
    /// When the provider last wrote the id down, in milliseconds since 1970. It does so
    /// for every start, wake-up and copy.
    pub written: Option<u64>,
}

/// How to recognise a provider by variables: the one with the id, then those with region and template.
const BY_VARIABLE: [(&str, &str, &str, &str); 9] = [
    ("e2b", "E2B_SANDBOX_ID", "", "E2B_TEMPLATE_ID"),
    ("daytona", "DAYTONA_SANDBOX_ID", "DAYTONA_REGION_ID", "DAYTONA_SANDBOX_SNAPSHOT"),
    ("modal", "MODAL_SANDBOX_ID", "MODAL_REGION", "MODAL_IMAGE_ID"),
    ("modal", "MODAL_TASK_ID", "MODAL_REGION", "MODAL_IMAGE_ID"),
    ("cloudflare", "CLOUDFLARE_DURABLE_OBJECT_ID", "CLOUDFLARE_REGION", ""),
    ("fly", "FLY_MACHINE_ID", "FLY_REGION", "FLY_IMAGE_REF"),
    ("render", "RENDER_INSTANCE_ID", "RENDER_REGION", "RENDER_SERVICE_NAME"),
    ("railway", "RAILWAY_REPLICA_ID", "RAILWAY_REPLICA_REGION", "RAILWAY_SERVICE_NAME"),
    ("codespaces", "CODESPACE_NAME", "", "GITHUB_REPOSITORY"),
];

const E2B_ID: &str = "/run/e2b/.E2B_SANDBOX_ID";
const E2B_TEMPLATE: &str = "/run/e2b/.E2B_TEMPLATE_ID";

/// Looks at files and variables. `variable` gives the value of an environment variable.
pub fn find(files: &mut Files, variable: impl Fn(&str) -> Option<String>) -> Provider {
    // The files come first: a copy of a running sandbox gets new ones, while the variables of a running process never change.
    if files.exists("/run/e2b") {
        let mut line = |path: &str| files.read(path).map(|raw| usable(&String::from_utf8_lossy(raw))).unwrap_or_default();
        let (id, template) = (line(E2B_ID), line(E2B_TEMPLATE));
        return Provider { name: "e2b", id, template, region: String::new(), written: files.changed(E2B_ID) };
    }
    let named = |name: &str| if name.is_empty() { String::new() } else { variable(name).unwrap_or_default() };
    for (name, id, region, template) in BY_VARIABLE {
        let id = usable(&named(id));
        if !id.is_empty() {
            return Provider { name, id, template: image_name(&named(template)), region: text::clean(named(region).as_bytes()), written: None };
        }
    }
    let first_is_theirs = files.read("/proc/1/stat").and_then(kernel::process).is_some_and(|p| p.name == b"sandbox-init");
    if first_is_theirs && (files.exists("/vercel") || files.exists("/run/vercel")) {
        // Vercel does not tell the sandbox its id: it has to come with the token or in WATCHFOR_ID.
        return Provider { name: "vercel", ..Provider::default() };
    }
    let container = files.read_up_to("/proc/self/mountinfo", 256 * 1024).and_then(kernel::container_id).unwrap_or_default();
    if variable("KUBERNETES_SERVICE_HOST").is_some() {
        // The host name is that of the pod, but for pods that use the network of their node: those all have the node's.
        let shared = files.read("/etc/hosts").is_some_and(|h| h.windows(12).any(|w| w == b"host network"));
        let id = if shared { distinct(files, &named("HOSTNAME")) } else { usable(&named("HOSTNAME")) };
        return Provider { name: "kubernetes", id, ..Provider::default() };
    }
    let name = if files.exists("/run/.containerenv") {
        "podman"
    } else if files.exists("/.dockerenv") {
        "docker"
    } else if container.is_empty() {
        return Provider::default();
    } else {
        "" // some other runtime
    };
    // The number that `docker ps` shows. The host name is the same by default, but it can be chosen, and with the
    // network of the host it is the host's: then all containers there would look like one that starts again and again.
    let id = if container.is_empty() { distinct(files, &named("HOSTNAME")) } else { container };
    Provider { name, id, ..Provider::default() }
}

/// A name that others may have, too, with something added that only this container has: when it was started.
fn distinct(files: &mut Files, name: &str) -> String {
    let started = files.read("/proc/1/stat").and_then(kernel::process).map(|p| p.started.to_le_bytes()).unwrap_or_default();
    let group = std::fs::read_link(files.path("/proc/self/ns/pid")).unwrap_or_default();
    let mut mix = digest::Context::new(&digest::SHA256);
    mix.update(&started);
    mix.update(group.as_os_str().as_encoded_bytes());
    mix.update(files.read("/proc/sys/kernel/random/boot_id").unwrap_or_default());
    let mut id: String = usable(name).chars().take(55).collect();
    if !id.is_empty() {
        id.push('-');
    }
    for byte in mix.finish().as_ref().iter().take(4) {
        let _ = write!(id, "{byte:02x}");
    }
    id
}

/// The folder in which a provider writes when it wakes or copies a sandbox.
pub fn watched_folder(files: &mut Files) -> Option<&'static str> {
    files.exists("/run/e2b").then_some("/run/e2b")
}

/// How people write the name.
pub fn title(name: &str) -> &str {
    let titles = [
        ("e2b", "E2B"),
        ("daytona", "Daytona"),
        ("modal", "Modal"),
        ("vercel", "Vercel"),
        ("cloudflare", "Cloudflare"),
        ("fly", "Fly.io"),
        ("render", "Render"),
        ("railway", "Railway"),
        ("codespaces", "GitHub Codespaces"),
        ("kubernetes", "Kubernetes"),
        ("docker", "Docker"),
        ("podman", "Podman"),
    ];
    titles.iter().find(|(short, _)| *short == name).map_or(name, |(_, long)| long)
}

/// An id with only the characters that a sandbox id may have.
fn usable(raw: &str) -> String {
    raw.trim().bytes().take(64).map(|c| if token::is_id_byte(c) { char::from(c) } else { '-' }).collect()
}

/// `registry.example/team/python:3.13@sha256:…` as `python:3.13`.
fn image_name(raw: &str) -> String {
    let name = raw.split('@').next().unwrap_or(raw);
    text::clean(name.rsplit('/').next().unwrap_or(name).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::captured;
    use std::path::Path;

    fn found(root: &Path, variables: &[(&str, &str)]) -> Provider {
        find(&mut Files::below(root), |name| variables.iter().find(|(n, _)| *n == name).map(|(_, v)| (*v).to_owned()))
    }

    #[test]
    fn providers_are_recognised() {
        let e2b = found(&captured("e2b"), &[("E2B_SANDBOX_ID", "stale-from-the-template")]);
        assert_eq!((e2b.name, e2b.id.as_str(), e2b.template.as_str()), ("e2b", "ilwe0o9dcj307tl6pgv99", "w4pbvk3i2051xbo8qsa1"));
        assert!(e2b.written.is_some());
        let variables = [
            ("DAYTONA_SANDBOX_ID", "11111111-2222-4333-8444-555555555555"),
            ("DAYTONA_REGION_ID", "eu"),
            ("DAYTONA_SANDBOX_SNAPSHOT", "registry.example/box/daytona-1:daytona"),
        ];
        let daytona = found(&captured("daytona"), &variables);
        assert_eq!((daytona.name, daytona.region.as_str(), daytona.template.as_str()), ("daytona", "eu", "daytona-1:daytona"));
        assert!(token::is_sandbox_id(&daytona.id));
        let modal = found(&captured("modal"), &[("MODAL_SANDBOX_ID", "sb-01"), ("MODAL_TASK_ID", "ta-01"), ("MODAL_REGION", "us-east")]);
        assert_eq!((modal.name, modal.id.as_str(), modal.region.as_str()), ("modal", "sb-01", "us-east"));
        assert_eq!(found(Path::new("/nowhere"), &[]), Provider::default());
        assert_eq!(found(Path::new("/nowhere"), &[("KUBERNETES_SERVICE_HOST", "10.0.0.1"), ("HOSTNAME", "pod-1")]).id, "pod-1");
    }

    #[test]
    fn containers_are_told_apart() {
        let root = std::env::temp_dir().join(format!("sandhopper-containers-{}", std::process::id()));
        for folder in ["proc/self", "proc/1", "run", "etc"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        let write = |path: &str, text: &str| std::fs::write(root.join(path), text).unwrap();
        let id = "0123456789ab".to_owned() + &"cd".repeat(26);
        write("run/.containerenv", "");
        write("proc/self/mountinfo", &format!("1 2 0:5 /containers/{id}/userdata/hostname /etc/hostname rw - tmpfs tmpfs rw\n"));
        // With the network of the host, HOSTNAME is the host's. Nobody needs to see it.
        let podman = found(&root, &[("HOSTNAME", "the-host")]);
        assert_eq!((podman.name, podman.id.as_str()), ("podman", "0123456789ab"));

        // No number to be seen, and a name that ten containers share.
        let stat = |started: u64| format!("1 (sh) S 0 1 1 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 1 0 {started} 1 1 18446744073709551615\n");
        write("proc/self/mountinfo", "");
        write("proc/1/stat", &stat(100));
        let first = found(&root, &[("HOSTNAME", "worker")]).id;
        assert_eq!(found(&root, &[("HOSTNAME", "worker")]).id, first, "the same one as long as it runs");
        write("proc/1/stat", &stat(200));
        let second = found(&root, &[("HOSTNAME", "worker")]).id;
        assert!(first != second && first.starts_with("worker-") && token::is_sandbox_id(&first), "{first} {second}");
        assert!(token::is_sandbox_id(&found(&root, &[("HOSTNAME", &"x".repeat(300))]).id));

        // Pods on the network of their node share its name.
        let pod = [("KUBERNETES_SERVICE_HOST", "10.0.0.1"), ("HOSTNAME", "node-7")];
        write("etc/hosts", "# Kubernetes-managed hosts file (host network).\n127.0.0.1 localhost\n");
        assert!(found(&root, &pod).id.starts_with("node-7-"));
        write("etc/hosts", "# Kubernetes-managed hosts file.\n127.0.0.1 localhost\n");
        assert_eq!(found(&root, &pod).id, "node-7");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn foreign_ids_become_usable() {
        assert_eq!(usable(" a/b\n"), "a-b");
        assert_eq!(usable(&"x".repeat(500)).len(), 64);
        assert_eq!(usable("\u{1b}[31mž"), "--31m--");
        assert_eq!(image_name("ghcr.io/x/python:3.13@sha256:0000"), "python:3.13");
        assert_eq!(image_name(""), "");
    }
}
