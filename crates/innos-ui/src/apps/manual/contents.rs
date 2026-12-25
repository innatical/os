#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Edition {
    Desktop,
    Server,
}

pub struct Page {
    pub slug: &'static str,
    pub name: &'static str,
    pub glyph: &'static str,
    pub source: &'static str,
}

impl Page {
    pub fn title(&self) -> &'static str {
        self.source.lines().next().map_or(self.name, |line| line.trim_start_matches("# "))
    }
}

pub struct Section {
    pub name: &'static str,
    pub pages: &'static [Page],
}

impl Edition {
    pub fn sections(self) -> &'static [Section] {
        match self {
            Self::Desktop => DESKTOP,
            Self::Server => SERVER,
        }
    }

    pub fn pages(self) -> impl Iterator<Item = &'static Page> {
        self.sections().iter().flat_map(|s| s.pages)
    }

    pub fn page(self, slug: &str) -> Option<&'static Page> {
        self.pages().find(|p| p.slug == slug)
    }

    pub fn after(self, slug: &str) -> Option<&'static Page> {
        self.pages().skip_while(|p| p.slug != slug).nth(1)
    }
}

macro_rules! pages {
    ($edition:literal: $($slug:literal $name:literal $glyph:literal),* $(,)?) => {
        &[$(Page {
            slug: $slug,
            name: $name,
            glyph: $glyph,
            source: include_str!(concat!("../../../../../docs/manual/", $edition, "/", $slug, ".md")),
        }),*]
    };
}

const DESKTOP: &[Section] = &[
    Section {
        name: "Getting started",
        pages: pages! { "desktop":
            "welcome" "Finding your way" "compass",
            "install" "Installing" "download",
        },
    },
    Section {
        name: "Every day",
        pages: pages! { "desktop":
            "windows" "Windows" "table-columns",
            "apps" "Getting apps" "grid-2",
            "files" "Files" "folder",
            "look" "Making it yours" "palette",
            "devices" "Wi-Fi and devices" "wifi",
            "shortcuts" "Shortcuts" "keyboard",
        },
    },
    Section {
        name: "Safe and private",
        pages: pages! { "desktop":
            "people" "Accounts" "users",
            "passwords" "Passwords" "key",
            "app-permissions" "What apps can see" "shield-check",
            "recovery-key" "Recovery key" "hard-drive",
            "security" "How it protects you" "lock",
        },
    },
    Section {
        name: "Looking after it",
        pages: pages! { "desktop":
            "updates" "Updates" "arrows-rotate",
            "terminal" "The terminal" "terminal",
            "help" "Fixing problems" "wrench",
        },
    },
];

const SERVER: &[Section] = &[
    Section {
        name: "Getting started",
        pages: pages! { "server":
            "welcome" "Getting to know it" "compass",
            "install" "Installing" "download",
        },
    },
    Section {
        name: "Using it",
        pages: pages! { "server":
            "services" "Services" "cube",
            "files" "Files" "folder",
            "people" "People" "users",
            "reaching" "Reaching it" "globe",
            "tailscale" "Tailscale" "link",
            "secrets" "Secrets" "key",
            "cloud-access" "Cloud access" "cloud",
            "security" "Security" "shield-check",
        },
    },
    Section {
        name: "Looking after it",
        pages: pages! { "server":
            "backups" "Backups" "clock-rotate-left",
            "updates" "Updates" "arrows-rotate",
            "alerts" "Alerts" "triangle-exclamation",
            "clusters" "Clusters" "server",
            "help" "Fixing problems" "wrench",
        },
    },
    Section {
        name: "Deploying",
        pages: pages! { "server":
            "deploys" "Your own services" "code-branch",
            "deploy-file" "The deploy file" "file-lines",
            "databases" "Databases" "database",
            "moving-postgres" "Moving Postgres" "arrow-right-arrow-left",
            "jobs" "Jobs" "calendar",
            "projects" "Projects" "box",
            "domains" "Domains" "browser",
            "visitors" "Visitors" "shield-check",
            "autoscaling" "Autoscaling" "gauge",
            "moving-from-kubernetes" "Moving from Kubernetes" "arrow-right-arrow-left",
        },
    },
    Section {
        name: "Automating",
        pages: pages! { "server":
            "command-line" "Command line" "terminal",
            "api" "The cluster API" "code",
            "events" "Events and checks" "bell",
            "monitoring" "Prometheus and tracing" "gauge-high",
            "terraform" "Terraform" "code",
            "config" "The config file" "sliders",
            "disk-providers" "Disk providers" "hard-drive",
            "dns-providers" "DNS providers" "globe",
        },
    },
];
