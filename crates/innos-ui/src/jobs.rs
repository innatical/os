use std::time::Duration;

use api::{ApiError, Job};
use gpui::{
    Animation, AnimationExt, AnyElement, IntoElement, ParentElement, Styled, Transformation, div,
    percentage, px, svg,
};

use crate::{errors::error_text, parts::tabular, theme::Theme, widgets::icon};

const STEPS: [(&str, &str); 14] = [
    ("preparing", "Preparing…"),
    ("downloading", "Downloading…"),
    ("unpacking", "Unpacking…"),
    ("building", "Building…"),
    ("starting", "Starting…"),
    ("checking", "Checking it runs…"),
    ("restoring", "Going back…"),
    ("removing", "Removing…"),
    ("backing_up", "Backing up…"),
    ("upgrading", "Upgrading…"),
    ("copying", "Copying to the new server…"),
    ("removing_original", "Removing the original…"),
    ("restoring_backup", "Restoring…"),
    ("stopping", "Stopping…"),
];

fn size(n: u64) -> String {
    let n = n as f64;
    if n >= 1e9 {
        format!("{:.1} GB", n / 1e9)
    } else if n >= 1e6 {
        format!("{} MB", (n / 1e6).round())
    } else {
        format!("{} kB", (n / 1e3).round())
    }
}

pub fn step_text(job: &Job) -> String {
    match job.progress.as_ref().filter(|_| job.step == "downloading") {
        Some(progress) => match progress.total {
            Some(total) => format!("Downloading {} / {}", size(progress.done), size(total)),
            None => format!("Downloading {}", size(progress.done)),
        },
        None => STEPS
            .iter()
            .find(|(s, _)| *s == job.step)
            .map(|(_, t)| (*t).to_owned())
            .unwrap_or_else(|| "Working…".into()),
    }
}

pub fn spinner(
    id: impl Into<gpui::ElementId>,
    size: f32,
    color: crate::color::Color,
) -> impl IntoElement {
    svg()
        .path("icons/ring.svg")
        .size(px(size))
        .text_color(color)
        .flex_none()
        .with_animation(
            id,
            Animation::new(Duration::from_millis(900)).repeat(),
            |el, t| el.with_transformation(Transformation::rotate(percentage(t))),
        )
}

pub fn working(job: Option<&Job>, color: crate::color::Color) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(spinner("working", 18., color).into_any_element())
        .child(
            div()
                .font_features(tabular())
                .child(job.map(step_text).unwrap_or_else(|| "Starting…".into())),
        )
        .text_color(color)
        .into_any_element()
}

pub fn job_problem(job: &Job, theme: &Theme) -> AnyElement {
    let what = match job.action.as_str() {
        "install" => "install",
        "update" => "change version",
        "settings" => "save settings",
        "backup" => "back up",
        "restore" => "restore",
        "remove" => "remove",
        "move" => "move",
        _ => "do that",
    };
    let reason = if job.error.as_deref() == Some("compose_failed") {
        "Docker reported a problem.".to_owned()
    } else {
        error_text(&ApiError::new(
            job.error.clone().unwrap_or_else(|| "server_error".into()),
        ))
    };
    let after = match job.action.as_str() {
        "update" => " It's back on the version it had before.",
        "settings" => " It's back on the settings it had before.",
        "restore" => " How it was just before is saved as a backup.",
        _ => "",
    };
    div()
        .flex()
        .flex_col()
        .gap_2()
        .px_4()
        .py_3()
        .rounded_2xl()
        .bg(theme.destructive.alpha(0.1))
        .text_color(theme.destructive)
        .text_size(px(14.))
        .child(
            div()
                .flex()
                .items_start()
                .gap(px(10.))
                .child(
                    icon("triangle-exclamation")
                        .size(px(14.))
                        .mt(px(2.))
                        .flex_none()
                        .text_color(theme.destructive),
                )
                .child(
                    div()
                        .min_w_0()
                        .child(format!("Couldn't {what}. {reason}{after}")),
                ),
        )
        .children(job.detail.clone().map(|detail| {
            div()
                .p_3()
                .rounded_xl()
                .bg(theme.background.alpha(0.6))
                .text_color(theme.foreground)
                .text_size(px(12.))
                .font_family(crate::MONO)
                .max_h(px(256.))
                .overflow_hidden()
                .child(detail)
        }))
        .into_any_element()
}
