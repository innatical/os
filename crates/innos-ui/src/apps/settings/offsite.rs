use std::collections::HashSet;

use api::{
    ApiError, BackupKeep, BackupPolicy, ConnectBucket, Recovery, RemoteService, RemoteServices, SavedCluster,
};
use gpui::{
    AnyElement, App, AppContext, ClipboardItem, Context, Entity, FontWeight, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, WeakEntity, Window,
    div, prelude::FluentBuilder, px,
};

use super::{
    backup_policy::{hint, keep_row, row, save_policy, stacked},
    kit::{TEXT, pills},
};
use crate::{
    MONO,
    data::{self, Query},
    dialog,
    errors::error_text,
    format::{local_moment, parse_moment, when},
    parts::{facts, problem, section},
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, TextInput, Variant, button, switch},
};

#[derive(Clone, Copy, PartialEq)]
enum Provider {
    Aws,
    R2,
    Spaces,
    B2,
    Other,
}

const PROVIDERS: [(Provider, &str); 5] = [
    (Provider::Aws, "Amazon S3"),
    (Provider::R2, "Cloudflare R2"),
    (Provider::Spaces, "DigitalOcean Spaces"),
    (Provider::B2, "Backblaze B2"),
    (Provider::Other, "Other"),
];

impl Provider {
    fn region(self) -> &'static str {
        match self {
            Provider::Aws => "us-east-1",
            Provider::R2 => "auto",
            Provider::Spaces => "nyc3",
            Provider::B2 => "us-west-004",
            Provider::Other => "",
        }
    }

    fn path_style(self) -> bool {
        matches!(self, Provider::R2 | Provider::B2)
    }

    fn endpoint(self, region: &str, account: &str) -> String {
        match self {
            Provider::Aws => format!("https://s3.{region}.amazonaws.com"),
            Provider::R2 => format!("https://{account}.r2.cloudflarestorage.com"),
            Provider::Spaces => format!("https://{region}.digitaloceanspaces.com"),
            Provider::B2 => format!("https://s3.{region}.backblazeb2.com"),
            Provider::Other => String::new(),
        }
    }
}

const OFFSITE_DAILY: [(u16, &str); 4] = [(7, "7"), (14, "14"), (30, "30"), (90, "90")];
const OFFSITE_WEEKLY: [(u16, &str); 4] = [(0, "None"), (4, "4"), (12, "12"), (26, "26")];
const OFFSITE_MONTHLY: [(u16, &str); 4] = [(0, "None"), (6, "6"), (12, "12"), (24, "24")];
const OFFSITE_REWIND: [(u8, &str); 4] = [
    (7, "1 week"),
    (14, "2 weeks"),
    (30, "30 days"),
    (90, "90 days"),
];

fn field(label: &'static str, input: Entity<TextInput>, theme: &Theme) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(
            div()
                .text_size(px(14.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.mist)
                .child(label),
        )
        .child(input)
}

fn optional(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

pub struct RecoveryKey {
    key: String,
    copied: bool,
}

impl RecoveryKey {
    pub fn show(key: String, cx: &mut App) {
        let view = cx.new(|_| Self { key, copied: false });
        dialog::show(view, cx);
    }
}

impl Render for RecoveryKey {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        dialog::card(576., &theme)
            .child(dialog::header(
                "Recovery key",
                "Save this recovery key somewhere safe. With it and the bucket's access keys you can restore on any server, even if every server is lost.",
                &theme,
            ))
            .child(
                div()
                    .p_4()
                    .rounded(px(16.))
                    .bg(theme.foreground.alpha(0.05))
                    .font_family(MONO)
                    .text_size(px(14.))
                    .child(self.key.clone()),
            )
            .child(dialog::footer([
                button(
                    "copy-recovery-key",
                    if self.copied { "Copied" } else { "Copy" },
                    Variant::Ghost,
                    Size::Default,
                    &theme,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(this.key.clone()));
                    this.copied = true;
                    cx.notify();
                }))
                .into_any_element(),
                button(
                    "saved-recovery-key",
                    "I've saved it",
                    Variant::Primary,
                    Size::Default,
                    &theme,
                )
                .on_click(|_, _, cx| dialog::close(cx))
                .into_any_element(),
            ]))
    }
}

struct RestoreAt {
    app: String,
    from: i64,
    to: i64,
    installed: bool,
    moment: Entity<TextInput>,
    bucket: WeakEntity<Bucket>,
    pending: bool,
    problem: Option<SharedString>,
}

impl RestoreAt {
    fn restore(&mut self, cx: &mut Context<Self>) {
        let Some(at) = parse_moment(self.moment.read(cx).value()) else {
            self.problem = Some("Write the time like 2026-03-14 15:09:26.".into());
            cx.notify();
            return;
        };
        if at < self.from || at > self.to {
            self.problem = Some(
                format!(
                    "Pick a time between {} and {}.",
                    local_moment(self.from),
                    local_moment(self.to)
                )
                .into(),
            );
            cx.notify();
            return;
        }
        let api = cx.global::<Session>().api.clone();
        let app = self.app.clone();
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = api.restore_remote(&app, None, Some(at)).await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                match result {
                    Ok(_) => {
                        let _ = this
                            .bucket
                            .update(cx, |bucket, cx| bucket.started(app.clone(), cx));
                        dialog::close(cx);
                    }
                    Err(error) => this.problem = Some(error_text(&error).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for RestoreAt {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let replaces = if self.installed {
            " This replaces the service's current data."
        } else {
            ""
        };
        dialog::card(576., &theme)
            .child(dialog::header(
                format!("Restore {} to a time", self.app),
                format!(
                    "Any second from {} to {} can be brought back.{replaces}",
                    local_moment(self.from),
                    local_moment(self.to)
                ),
                &theme,
            ))
            .child(field("Time", self.moment.clone(), &theme))
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .child(dialog::footer([
                button("cancel", "Cancel", Variant::Ghost, Size::Default, &theme)
                    .on_click(|_, _, cx| dialog::close(cx))
                    .into_any_element(),
                button(
                    "restore-at",
                    if self.pending {
                        "Starting…"
                    } else {
                        "Restore"
                    },
                    if self.installed {
                        Variant::Destructive
                    } else {
                        Variant::Primary
                    },
                    Size::Default,
                    &theme,
                )
                .disabled(self.pending)
                .when(!self.pending, |el| {
                    el.on_click(cx.listener(|this, _, _, cx| this.restore(cx)))
                })
                .into_any_element(),
            ]))
    }
}

pub struct Bucket {
    offsite: Entity<Query<data::Offsite>>,
    policies: Entity<Query<data::BackupPolicies>>,
    provider: Provider,
    path_style: bool,
    account: Entity<TextInput>,
    endpoint: Entity<TextInput>,
    region: Entity<TextInput>,
    bucket: Entity<TextInput>,
    prefix: Entity<TextInput>,
    access: Entity<TextInput>,
    secret: Entity<TextInput>,
    recovery: Entity<TextInput>,
    pending: bool,
    problem: Option<SharedString>,
    remote: Option<Result<RemoteServices, SharedString>>,
    loading: bool,
    restoring: HashSet<String>,
    everything: bool,
    clusters: Vec<SavedCluster>,
}

impl Bucket {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let offsite = data::watch::<data::Offsite, _>(cx);
        cx.observe(&offsite, |this, offsite, cx| {
            let connected = offsite
                .read(cx)
                .data
                .as_ref()
                .is_some_and(|o| o.target.is_some());
            if !connected {
                this.remote = None;
            } else if this.remote.is_none() && !this.loading {
                this.load(cx);
            }
        })
        .detach();
        crate::sync::on(&["backups"], cx, |this, cx| {
            if this.connected(cx) && !this.loading {
                this.load(cx);
            }
        });
        let input = |placeholder: &'static str, cx: &mut Context<Self>| {
            cx.new(|cx| TextInput::new(cx).placeholder(placeholder))
        };
        let secret = |placeholder: &'static str, cx: &mut Context<Self>| {
            cx.new(|cx| TextInput::new(cx).placeholder(placeholder).secret())
        };
        let region = input("us-east-1", cx);
        region.update(cx, |input, cx| input.set_value(Provider::Aws.region(), cx));
        let mut this = Self {
            offsite,
            policies: data::watch::<data::BackupPolicies, _>(cx),
            provider: Provider::Aws,
            path_style: false,
            account: input("Account ID", cx),
            endpoint: input("https://", cx),
            region,
            bucket: input("my-backups", cx),
            prefix: input("innos", cx),
            access: input("Access key ID", cx),
            secret: secret("Secret access key", cx),
            recovery: secret("innos-backup-…", cx),
            pending: false,
            problem: None,
            remote: None,
            loading: false,
            restoring: HashSet::new(),
            everything: false,
            clusters: Vec::new(),
        };
        if this.connected(cx) {
            this.load(cx);
        }
        this
    }

    fn connected(&self, cx: &App) -> bool {
        self.offsite
            .read(cx)
            .data
            .as_ref()
            .is_some_and(|o| o.target.is_some())
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        self.loading = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = api.remote_backups().await;
            let clusters = api.saved_clusters().await;
            let _ = this.update(cx, |this, cx| {
                this.loading = false;
                if let Ok(found) = clusters {
                    this.clusters = found.clusters;
                }
                this.remote = Some(result.map_err(|e| error_text(&e).into()));
                cx.notify();
            });
        })
        .detach();
    }

    fn started(&mut self, app: String, cx: &mut Context<Self>) {
        self.restoring.insert(app);
        data::refresh::<data::Jobs>(cx);
        data::refresh::<data::Backups>(cx);
        cx.notify();
    }

    fn pick_provider(&mut self, provider: Provider, cx: &mut Context<Self>) {
        self.provider = provider;
        self.path_style = provider.path_style();
        self.region
            .update(cx, |input, cx| input.set_value(provider.region(), cx));
        self.problem = None;
        cx.notify();
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        let value = |input: &Entity<TextInput>, cx: &App| input.read(cx).value().trim().to_owned();
        let region = value(&self.region, cx);
        let account = value(&self.account, cx);
        let endpoint = match self.provider {
            Provider::Other => value(&self.endpoint, cx),
            Provider::R2 if account.is_empty() => {
                self.problem = Some("Enter your Cloudflare account ID.".into());
                cx.notify();
                return;
            }
            provider => provider.endpoint(&region, &account),
        };
        let bucket = ConnectBucket {
            endpoint,
            region,
            bucket: value(&self.bucket, cx),
            prefix: value(&self.prefix, cx),
            path_style: self.path_style,
            access_key: optional(self.access.read(cx).value()),
            secret_key: optional(self.secret.read(cx).value()),
            recovery_key: optional(self.recovery.read(cx).value()),
        };
        let api = cx.global::<Session>().api.clone();
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = api.connect_bucket(bucket).await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                match result {
                    Ok(connected) => {
                        for input in [&this.access, &this.secret, &this.recovery] {
                            input.update(cx, |input, cx| input.clear(cx));
                        }
                        if let Some(key) = connected.recovery_key {
                            RecoveryKey::show(key, cx);
                        }
                        this.remote = None;
                        data::refresh::<data::Offsite>(cx);
                        data::refresh::<data::BackupPolicies>(cx);
                    }
                    Err(error) => this.problem = Some(error_text(&error).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn show_key(&mut self, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        self.problem = None;
        cx.spawn(async move |this, cx| {
            let result = api.backup_recovery_key().await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(key) => RecoveryKey::show(key, cx),
                    Err(error) => this.problem = Some(error_text(&error).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn ask_disconnect(&mut self, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        dialog::confirm(
            "Disconnect the bucket?",
            "New backups stay on your servers only. Backups already in the bucket are left there.",
            "Disconnect",
            move |_, cx| {
                let _ = this.update(cx, |this, cx| this.disconnect(cx));
            },
            cx,
        );
    }

    fn disconnect(&mut self, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result: Result<_, ApiError> = api.disconnect_bucket().await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                if let Err(error) = result {
                    this.problem = Some(error_text(&error).into());
                }
                this.remote = None;
                data::refresh::<data::Offsite>(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn set_policy(&mut self, policy: BackupPolicy, cx: &mut Context<Self>) {
        self.problem = None;
        save_policy(policy, cx, |this, problem| this.problem = problem);
    }

    fn restore(&mut self, app: &RemoteService, cx: &mut Context<Self>) {
        let name = app.service.clone();
        let this = cx.entity().downgrade();
        let run = move |cx: &mut App| {
            let name = name.clone();
            let _ = this.update(cx, |this, cx| {
                let api = cx.global::<Session>().api.clone();
                this.problem = None;
                cx.spawn(async move |this, cx| {
                    let result = api.restore_remote(&name, None, None).await;
                    let _ = this.update(cx, |this, cx| match result {
                        Ok(_) => this.started(name, cx),
                        Err(error) => {
                            this.problem = Some(error_text(&error).into());
                            cx.notify();
                        }
                    });
                })
                .detach();
            });
        };
        if app.installed {
            dialog::confirm(
                format!("Restore {} from the bucket?", app.service),
                "This replaces the service's current data with its newest backup in the bucket.",
                "Restore",
                move |_, cx| run(cx),
                cx,
            );
        } else {
            run(cx);
        }
    }

    fn restore_at(&mut self, app: &RemoteService, cx: &mut Context<Self>) {
        let Some(window) = app.rewind.as_ref() else {
            return;
        };
        let (from, to) = (window.from, window.to);
        let moment = cx.new(|cx| {
            let mut input = TextInput::new(cx).placeholder("2026-03-14 15:09:26").mono();
            input.set_value(local_moment(to), cx);
            input
        });
        let bucket = cx.entity().downgrade();
        let view = cx.new(|_| RestoreAt {
            app: app.service.clone(),
            from,
            to,
            installed: app.installed,
            moment,
            bucket,
            pending: false,
            problem: None,
        });
        dialog::show(view, cx);
    }

    fn restore_everything(&mut self, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        self.everything = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = api.restore_everything_remote().await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(_) => {
                        data::refresh::<data::Jobs>(cx);
                        data::refresh::<data::Apps>(cx);
                    }
                    Err(error) => {
                        this.everything = false;
                        this.problem = Some(error_text(&error).into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn form(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        let provider = pills(
            "bucket-provider",
            self.provider,
            &PROVIDERS,
            theme,
            move |provider, _, cx| {
                let _ = this.update(cx, |this, cx| this.pick_provider(provider, cx));
            },
        );
        let other = self.provider == Provider::Other;
        let pending = self.pending;
        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(hint(
                "Send backups to an S3 bucket so services can come back even if every server is lost. They're encrypted before they leave the server.",
                theme,
            ))
            .child(div().flex().child(provider))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .max_w(px(480.))
                    .when(self.provider == Provider::R2, |el| {
                        el.child(field("Account ID", self.account.clone(), theme))
                    })
                    .when(other, |el| {
                        el.child(field("Endpoint", self.endpoint.clone(), theme))
                    })
                    .when(self.provider != Provider::R2, |el| {
                        el.child(field("Region", self.region.clone(), theme))
                    })
                    .child(field("Bucket", self.bucket.clone(), theme))
                    .child(field("Folder", self.prefix.clone(), theme))
                    .child(field("Access key ID", self.access.clone(), theme))
                    .child(field("Secret access key", self.secret.clone(), theme))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(field("Recovery key", self.recovery.clone(), theme))
                            .child(hint(
                                "Only if this bucket already has innaticalOS backups.",
                                theme,
                            )),
                    )
                    .when(other, |el| {
                        el.child(row(
                            "Path-style addresses",
                            "Turn this on if your provider doesn't support bucket subdomains.",
                            switch("bucket-path-style", self.path_style, false, theme).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.path_style = !this.path_style;
                                    cx.notify();
                                }),
                            ),
                            theme,
                        ))
                    }),
            )
            .children(self.problem.clone().map(|p| problem(p, theme)))
            .child(
                div().flex().child(
                    button(
                        "connect-bucket",
                        if pending { "Connecting…" } else { "Connect" },
                        Variant::Primary,
                        Size::Default,
                        theme,
                    )
                    .disabled(pending)
                    .when(!pending, |el| {
                        el.on_click(cx.listener(|this, _, _, cx| this.connect(cx)))
                    }),
                ),
            )
            .into_any_element()
    }

    fn connected_view(
        &self,
        offsite: &api::Offsite,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(target) = offsite.target.as_ref() else {
            return div().into_any_element();
        };
        let status = &offsite.status;
        let line = if status.uploading {
            "Sending backups now.".to_string()
        } else if status.waiting > 0 {
            format!(
                "{} {} waiting to be sent.",
                status.waiting,
                if status.waiting == 1 {
                    "backup is"
                } else {
                    "backups are"
                }
            )
        } else if let Some(last) = status.last_upload {
            format!(
                "Up to date. Last sent {}.",
                when(last * 1000).to_lowercase()
            )
        } else {
            "Nothing has been sent yet.".to_string()
        };
        let mut rows = vec![
            ("Endpoint", target.endpoint.clone()),
            ("Bucket", target.bucket.clone()),
        ];
        if !target.prefix.is_empty() {
            rows.push(("Folder", target.prefix.clone()));
        }
        let pending = self.pending;
        let policy = self.policies.read(cx).data.as_ref().map(|p| p.policy);
        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(facts(rows, theme))
            .child(div().text_color(theme.mist).child(line))
            .children(status.problem.clone().map(|p| problem(p, theme)))
            .children(self.problem.clone().map(|p| problem(p, theme)))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        button(
                            "show-recovery-key",
                            "Show recovery key",
                            Variant::Secondary,
                            Size::Small,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.show_key(cx))),
                    )
                    .child(
                        button(
                            "disconnect-bucket",
                            if pending {
                                "Disconnecting…"
                            } else {
                                "Disconnect"
                            },
                            Variant::Ghost,
                            Size::Small,
                            theme,
                        )
                        .text_color(theme.mist)
                        .disabled(pending)
                        .when(!pending, |el| {
                            el.on_click(cx.listener(|this, _, _, cx| this.ask_disconnect(cx)))
                        }),
                    ),
            )
            .children(policy.map(|policy| self.offsite_policy(policy, theme, cx)))
            .into_any_element()
    }

    fn offsite_policy(
        &self,
        policy: BackupPolicy,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entity = cx.entity().downgrade();
        let pick = {
            let entity = entity.clone();
            move |change: fn(BackupKeep, u16) -> BackupKeep| {
                let entity = entity.clone();
                move |value: u16, _: &mut Window, cx: &mut App| {
                    let offsite_keep = change(policy.offsite_keep, value);
                    let _ = entity.update(cx, |this, cx| {
                        this.set_policy(
                            BackupPolicy {
                                offsite_keep,
                                ..policy
                            },
                            cx,
                        )
                    });
                }
            }
        };
        let keep = policy.offsite_keep;
        let rewind = pills(
            "offsite-rewind",
            policy.offsite_rewind_days,
            &OFFSITE_REWIND,
            theme,
            move |offsite_rewind_days, _, cx| {
                let _ = entity.update(cx, |this, cx| {
                    this.set_policy(
                        BackupPolicy {
                            offsite_rewind_days,
                            ..policy
                        },
                        cx,
                    )
                });
            },
        );
        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(row(
                "Send backups to the bucket",
                "Every service's backups are copied to the bucket after they're made.",
                switch("offsite-enabled", policy.offsite, false, theme).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.set_policy(
                            BackupPolicy {
                                offsite: !policy.offsite,
                                ..policy
                            },
                            cx,
                        )
                    },
                )),
                theme,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .when(!policy.offsite, |el| el.opacity(0.5))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Keep in the bucket"),
                            )
                            .child(hint(
                                "The bucket can keep backups for longer than your servers do.",
                                theme,
                            ))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .mt_2()
                                    .child(keep_row(
                                        "offsite-daily",
                                        "Daily",
                                        keep.daily,
                                        &OFFSITE_DAILY,
                                        theme,
                                        pick(|k, daily| BackupKeep { daily, ..k }),
                                    ))
                                    .child(keep_row(
                                        "offsite-weekly",
                                        "Weekly",
                                        keep.weekly,
                                        &OFFSITE_WEEKLY,
                                        theme,
                                        pick(|k, weekly| BackupKeep { weekly, ..k }),
                                    ))
                                    .child(keep_row(
                                        "offsite-monthly",
                                        "Monthly",
                                        keep.monthly,
                                        &OFFSITE_MONTHLY,
                                        theme,
                                        pick(|k, monthly| BackupKeep { monthly, ..k }),
                                    )),
                            ),
                    )
                    .child(stacked(
                        "Rewind window in the bucket",
                        "How far back databases can go when restoring from the bucket.",
                        rewind,
                        theme,
                    )),
            )
            .into_any_element()
    }

    fn ask_bring(&mut self, cluster: &SavedCluster, anyway: bool, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let id = cluster.id.clone();
        dialog::confirm(
            format!("Bring {} back here?", cluster.name),
            "Its people, roles, secrets, services and data come to these servers. You keep the password you have now.",
            "Bring back",
            move |_, cx| {
                let id = id.clone();
                let _ = this.update(cx, |this, cx| this.bring(id, anyway, cx));
            },
            cx,
        );
    }

    fn bring(&mut self, id: String, anyway: bool, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = api.restore_cluster(&id, anyway).await;
            let _ = this.update(cx, |this, cx| {
                if let Err(error) = result {
                    this.problem = Some(error_text(&error).into());
                }
                data::refresh::<data::Offsite>(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn clusters_view(&self, recovery: Option<&Recovery>, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let others: Vec<&SavedCluster> = self.clusters.iter().filter(|cluster| !cluster.mine).collect();
        if others.is_empty() && recovery.is_none() {
            return None;
        }
        let going = recovery.is_some_and(Recovery::going);
        let stopped = recovery.is_some_and(|now| now.step == "stopped");
        let anyway = stopped && recovery.is_some_and(|now| !now.failed.is_empty());
        let mut body = div().flex().flex_col().gap_4().child(hint(
            "The bucket also has copies of whole clusters, with their people, roles, secrets and deploy file.",
            theme,
        ));
        if let Some(now) = recovery {
            body = body.child(div().text_color(theme.mist).child(now.about()));
            for (service, error) in &now.failed {
                body = body.child(problem(format!("{service} couldn't be restored: {error}"), theme));
            }
            body = body.children(now.problem.clone().map(|text| problem(text, theme)));
        }
        for cluster in others {
            let count = |number: usize, one: &str, more: &str| format!("{number} {}", if number == 1 { one } else { more });
            let about = format!(
                "{} and {} on {}. Saved {}.",
                count(cluster.services.len(), "service", "services"),
                count(cluster.people, "person", "people"),
                count(cluster.servers.len(), "server", "servers"),
                when(cluster.at * 1000).to_lowercase()
            );
            let label = match (going, anyway) {
                (true, _) => "Bringing back…",
                (_, true) => "Go on without that data",
                _ => "Bring back",
            };
            let bring = {
                let cluster = cluster.clone();
                button(
                    SharedString::from(format!("bring-back-{}", cluster.id)),
                    label,
                    Variant::Secondary,
                    Size::Small,
                    theme,
                )
                .disabled(going)
                .when(!going, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| this.ask_bring(&cluster, anyway, cx)))
                })
            };
            body = body.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x_4()
                    .gap_y_2()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .min_w(px(TEXT))
                            .flex_1()
                            .child(div().font_weight(FontWeight::SEMIBOLD).child(cluster.name.clone()))
                            .child(hint(about, theme)),
                    )
                    .child(bring),
            );
        }
        Some(section("Bring back a cluster", None, body.into_any_element()).into_any_element())
    }

    fn remote_view(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let refresh = button(
            "refresh-remote",
            if self.loading {
                "Loading…"
            } else {
                "Refresh"
            },
            Variant::Ghost,
            Size::Small,
            theme,
        )
        .text_color(theme.mist)
        .disabled(self.loading)
        .when(!self.loading, |el| {
            el.on_click(cx.listener(|this, _, _, cx| this.load(cx)))
        })
        .into_any_element();
        let body: AnyElement = match &self.remote {
            None => hint("Looking in the bucket…", theme).into_any_element(),
            Some(Err(error)) => problem(error.clone(), theme).into_any_element(),
            Some(Ok(remote)) if remote.services.is_empty() => {
                hint("There are no backups in the bucket yet.", theme).into_any_element()
            }
            Some(Ok(remote)) => {
                let missing = remote.services.iter().any(|a| !a.installed);
                let mut list = div().flex().flex_col().gap_4();
                for app in &remote.services {
                    list = list.child(self.remote_app(app, theme, cx));
                }
                div()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .child(hint(
                        "Restores run in the background. You can follow them in your jobs.",
                        theme,
                    ))
                    .when(missing, |el| {
                        let everything = self.everything;
                        el.child(
                            div().flex().child(
                                button(
                                    "restore-everything",
                                    if everything {
                                        "Restoring…"
                                    } else {
                                        "Restore everything missing"
                                    },
                                    Variant::Primary,
                                    Size::Default,
                                    theme,
                                )
                                .disabled(everything)
                                .when(!everything, |el| {
                                    el.on_click(
                                        cx.listener(|this, _, _, cx| this.restore_everything(cx)),
                                    )
                                }),
                            ),
                        )
                    })
                    .child(list)
                    .into_any_element()
            }
        };
        section("Restore from the bucket", Some(refresh), body).into_any_element()
    }

    fn remote_app(&self, app: &RemoteService, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let newest = app.backups.iter().map(|b| b.created_at).max();
        let started = self.restoring.contains(&app.service) || (self.everything && !app.installed);
        let mut about = match newest {
            Some(ms) => format!("Newest backup {}.", when(ms).to_lowercase()),
            None => "Only database changes are in the bucket.".to_string(),
        };
        if !app.installed {
            about.push_str(" Not installed.");
        }
        let restore = {
            let app = app.clone();
            button(
                SharedString::from(format!("restore-remote-{}", app.service)),
                if started { "Restoring…" } else { "Restore" },
                Variant::Secondary,
                Size::Small,
                theme,
            )
            .disabled(started || newest.is_none())
            .when(!started && newest.is_some(), |el| {
                el.on_click(cx.listener(move |this, _, _, cx| this.restore(&app, cx)))
            })
        };
        let at = app.rewind.is_some().then(|| {
            let app = app.clone();
            button(
                SharedString::from(format!("restore-at-{}", app.service)),
                "Restore to a time…",
                Variant::Ghost,
                Size::Small,
                theme,
            )
            .disabled(started)
            .when(!started, |el| {
                el.on_click(cx.listener(move |this, _, _, cx| this.restore_at(&app, cx)))
            })
        });
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_4()
            .gap_y_2()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .min_w(px(TEXT))
                    .flex_1()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(app.service.clone()),
                    )
                    .child(hint(about, theme)),
            )
            .child(div().flex().gap_2().children(at).child(restore))
            .into_any_element()
    }
}

impl Render for Bucket {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let query = self.offsite.read(cx);
        let error = query.error.as_ref().map(error_text);
        let Some(offsite) = query.data.clone() else {
            return div().children(error.map(|e| problem(e, &theme)));
        };
        let connected = offsite.target.is_some();
        let body = if connected {
            self.connected_view(&offsite, &theme, cx)
        } else {
            self.form(&theme, cx)
        };
        div()
            .flex()
            .flex_col()
            .gap_8()
            .child(section("Offsite backups", None, body))
            .children(connected.then(|| self.clusters_view(offsite.status.recovery.as_ref(), &theme, cx)).flatten())
            .when(connected, |el| el.child(self.remote_view(&theme, cx)))
            .children(error.map(|e| problem(e, &theme)))
    }
}
