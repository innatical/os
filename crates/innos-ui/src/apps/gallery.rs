use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{
    AnyElement, AppContext, ClickEvent, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Render, SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};

use crate::{
    apps::{
        settings::{
            appearance::{ACCENTS, chip, swatch},
            kit::{notice, setting, slider},
        },
        sidebar::{self, nav_item, sidebar_heading, sidebar_item, split_with},
    },
    chart::{Chart, Series, dial, sparkline},
    color::Color,
    FONT, context_menu,
    dialog::{self, Dialogs},
    icon_set,
    menu,
    parts::{big, display, facts, label, link, meter, pending, pills, problem, qr, section},
    select::Select,
    theme::Theme,
    welcome::{field, steps, text_button},
    widgets::{Disable, Size, TextInput, Variant, button, checkbox, icon, icon_button, switch},
};

pub const KEY: &str = "gallery";
pub const NAME: &str = "UI Gallery";

static HIDDEN: AtomicBool = AtomicBool::new(false);

pub fn enabled() -> bool {
    (cfg!(debug_assertions) || option_env!("INNOS_GALLERY").is_some()) && !HIDDEN.load(Ordering::Relaxed)
}

/// Leaves the gallery out of debug builds too, so they look like a release.
pub fn hide() {
    HIDDEN.store(true, Ordering::Relaxed);
}

pub fn dock_icon() -> crate::dock::DockIcon {
    crate::dock::DockIcon::App { name: NAME.into(), image: None, glyph: false, hue: None }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Buttons,
    Inputs,
    Choices,
    Feedback,
    Data,
    Type,
    Menus,
    Colors,
    Icons,
}

const PAGES: [(Page, &str, &str); 9] = [
    (Page::Buttons, "Buttons", "circle"),
    (Page::Inputs, "Inputs", "keyboard"),
    (Page::Choices, "Choices", "sliders"),
    (Page::Feedback, "Feedback", "circle-exclamation"),
    (Page::Data, "Data", "gauge"),
    (Page::Type, "Type", "pen"),
    (Page::Menus, "Menus", "ellipsis"),
    (Page::Colors, "Colors", "palette"),
    (Page::Icons, "Icons", "star"),
];

const VARIANTS: [(Variant, &str); 5] = [
    (Variant::Primary, "Primary"),
    (Variant::Secondary, "Secondary"),
    (Variant::Ghost, "Ghost"),
    (Variant::Outline, "Outline"),
    (Variant::Destructive, "Destructive"),
];

const SIZES: [(Size, &str); 3] = [(Size::Small, "Small"), (Size::Default, "Default"), (Size::Large, "Large")];

#[derive(Clone, Copy, PartialEq)]
enum Span {
    Day,
    Week,
    Month,
}

pub struct Gallery {
    page: Page,
    inputs: Vec<(&'static str, Entity<TextInput>)>,
    switches: [bool; 2],
    checks: [bool; 3],
    chip: usize,
    span: Span,
    select: SharedString,
    select_open: bool,
    percent: f64,
    level: f32,
    step: usize,
    hover: Option<usize>,
    filter: Entity<TextInput>,
}

impl Gallery {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let field = |cx: &mut Context<Self>, make: fn(TextInput) -> TextInput| {
            let input = cx.new(|cx| make(TextInput::new(cx)));
            cx.observe(&input, |_, _, cx| cx.notify()).detach();
            input
        };
        let inputs = vec![
            ("Default", field(cx, |i| i.placeholder("Placeholder"))),
            ("Leading glyph, 40px", field(cx, |i| i.placeholder("Search").leading("magnifying-glass").height(40.))),
            ("Compact, 36px", field(cx, |i| i.placeholder("Compact").height(36.))),
            ("Monospace", field(cx, |i| i.placeholder("#1e6feb").mono())),
            ("Secret", field(cx, |i| i.placeholder("Password").secret())),
            ("Multiline, 4 rows", field(cx, |i| i.placeholder("Write a few lines").rows(4))),
            ("Markdown", field(cx, |i| i.placeholder("**Bold** and _italic_").markdown().rows(3))),
            ("Outlined", field(cx, |i| i.placeholder("Border, no fill").outlined())),
            ("Ringless", field(cx, |i| i.placeholder("Focus shows on the border").ringless())),
            ("Bare", field(cx, |i| i.placeholder("No chrome at all").bare())),
        ];
        let disabled = cx.new(|cx| {
            let mut input = TextInput::new(cx).placeholder("Disabled");
            input.set_value("Can't edit this", cx);
            input.set_disabled(true, cx);
            input
        });
        let mut inputs = inputs;
        inputs.push(("Disabled", disabled));
        let filter = cx.new(|cx| TextInput::new(cx).placeholder("Filter icons").leading("magnifying-glass").height(40.));
        let this = cx.entity().downgrade();
        filter.update(cx, |input, _| {
            input.on_change(move |_, cx| {
                let _ = this.update(cx, |_, cx| cx.notify());
            })
        });
        Self {
            page: Page::Buttons,
            inputs,
            switches: [true, false],
            checks: [true, false, true],
            chip: 0,
            span: Span::Week,
            select: "two".into(),
            select_open: false,
            percent: 62.,
            level: 0.4,
            step: 1,
            hover: None,
            filter,
        }
    }

    fn go(&mut self, page: Page, cx: &mut Context<Self>) {
        if let Some((_, name, _)) = PAGES.iter().find(|p| p.0 == page) {
            sidebar::show(cx.entity_id(), *name, cx);
        }
        self.page = page;
        cx.notify();
    }

    fn buttons(&self, theme: &Theme) -> AnyElement {
        let mut grid = div().flex().flex_col().gap_4();
        for (size, size_name) in SIZES {
            let mut row = div().flex().flex_wrap().items_center().gap_3();
            for (variant, name) in VARIANTS {
                row = row.child(button(SharedString::from(format!("{name}-{size_name}")), name, variant, size, theme));
            }
            grid = grid.child(specimen(size_name, row, theme));
        }
        let glyphs = div()
            .flex()
            .gap_3()
            .child(icon_button("ib-plus", "plus", theme))
            .child(icon_button("ib-gear", "gear", theme))
            .child(icon_button("ib-trash", "trash", theme))
            .child(
                button("with-icon", "With icon", Variant::Primary, Size::Default, theme)
                    .child(icon("plus").size(px(12.)).text_color(Color::WHITE)),
            );
        let disabled = div()
            .flex()
            .gap_3()
            .children(VARIANTS.map(|(v, name)| {
                button(SharedString::from(format!("off-{name}")), name, v, Size::Default, theme).disabled(true)
            }));
        let links = div()
            .flex()
            .items_center()
            .gap_6()
            .child(link("link", "A link", theme))
            .child(text_button("text-button", "Text button", theme)).child(dialog::confirm_button(
            "confirm",
            "Remove",
            "Remove this thing?",
            "The confirm button opens the standard destructive dialog.",
            false,
            theme,
            |_| {},
        ));
        page(
            "Buttons",
            "widgets::button in every variant and size",
            vec![
                section("Variants × sizes", None, grid).into_any_element(),
                section("Icon buttons", None, glyphs).into_any_element(),
                section("Disabled", None, disabled).into_any_element(),
                section("Links", None, links).into_any_element(),
            ],
            theme,
        )
    }

    fn inputs(&self, theme: &Theme, cx: &Context<Self>) -> AnyElement {
        let mut list = div().flex().flex_col().gap_5().max_w(px(480.));
        for (name, input) in &self.inputs {
            let value = input.read(cx).value().to_owned();
            let echo = (!value.is_empty()).then(|| div().text_size(px(12.)).text_color(theme.mist).child(format!("value: {value:?}")));
            list = list.child(specimen(*name, div().flex().flex_col().gap_1().child(input.clone()).children(echo), theme));
        }
        let labelled = self.inputs[0].1.clone();
        let labelled = div()
            .flex()
            .flex_col()
            .gap_5()
            .max_w(px(480.))
            .child(field("Field with a label", labelled.clone(), None))
            .child(field("Field with a note", labelled, Some(("This name is already taken.", theme.destructive))));
        page(
            "Inputs",
            "widgets::TextInput with each builder option",
            vec![
                list.into_any_element(),
                section("welcome::field", None, labelled).into_any_element(),
            ],
            theme,
        )
    }

    fn choices(&self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let mut switches = div().flex().items_center().gap_6();
        for i in 0..2 {
            switches = switches.child(
                switch(("switch", i), self.switches[i], false, theme)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.switches[i] = !this.switches[i];
                        cx.notify();
                    })),
            );
        }
        switches = switches
            .child(switch("switch-off-on", true, true, theme))
            .child(switch("switch-off-off", false, true, theme));

        let mut checks = div().flex().items_center().gap_6();
        for (i, color) in [theme.primary, theme.destructive, theme.series_2].into_iter().enumerate() {
            checks = checks.child(
                checkbox(("check", i), self.checks[i], color, theme).on_click(cx.listener(move |this, _, _, cx| {
                    this.checks[i] = !this.checks[i];
                    cx.notify();
                })),
            );
        }

        let this = cx.entity().downgrade();
        let span = pills(
            "span",
            self.span,
            &[(Span::Day, "Day"), (Span::Week, "Week"), (Span::Month, "Month")],
            theme,
            move |span, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.span = span;
                    cx.notify();
                });
            },
        );

        let mut select = Select::new(
            "select",
            [("one", "First option"), ("two", "Second option"), ("three", "A much longer third option")]
                .map(|(v, l)| (SharedString::from(v), SharedString::from(l)))
                .to_vec(),
            self.select.clone(),
        );
        select.open = self.select_open;
        select.width = 220.;
        let (toggle, pick) = (cx.entity().downgrade(), cx.entity().downgrade());
        let select = select.render(
            theme,
            move |open, _, cx| {
                let _ = toggle.update(cx, |this, cx| {
                    this.select_open = open;
                    cx.notify();
                });
            },
            move |value, _, cx| {
                let _ = pick.update(cx, |this, cx| {
                    this.select = value;
                    cx.notify();
                });
            },
        );
        let mut compact = Select::new("select-compact", vec![("a".into(), "Compact, 36px".into())], "a");
        compact.height = 36.;
        let mut off = Select::new("select-off", vec![("a".into(), "Disabled".into())], "a");
        off.disabled = true;
        let selects = div()
            .flex()
            .flex_wrap()
            .gap_3()
            .child(select)
            .child(compact.render(theme, |_, _, _| {}, |_, _, _| {}))
            .child(off.render(theme, |_, _, _| {}, |_, _, _| {}));

        let mut chips = div().flex().flex_wrap().gap_2();
        for (i, name) in ["Chip", "With swatch", "Another"].into_iter().enumerate() {
            chips = chips.child(
                chip(("chip", i), self.chip == i, theme)
                    .px_4()
                    .when(i == 1, |el| el.pl_2().child(div().size_5().rounded_full().bg(theme.primary)))
                    .child(name)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.chip = i;
                        cx.notify();
                    })),
            );
        }
        let mut swatches = div().flex().gap_1();
        for (i, color) in crate::palette::vivid().take(6).enumerate() {
            swatches = swatches.child(swatch(("swatch", i), color, i == 0, theme));
        }

        let this = cx.entity().downgrade();
        let level = slider("level", self.level, false, theme, window, cx, move |at, _, _, cx| {
            let _ = this.update(cx, |this, cx| {
                this.level = at;
                cx.notify();
            });
        });
        let level_off = slider("level-off", 0.7, true, theme, window, cx, |_, _, _, _| {});
        let sliders = div()
            .flex()
            .flex_col()
            .gap_4()
            .max_w(px(360.))
            .child(specimen(SharedString::from(format!("{:.0}%", self.level * 100.)), level, theme))
            .child(specimen("Disabled", level_off, theme));
        let rows = div()
            .flex()
            .flex_col()
            .gap_5()
            .max_w(px(560.))
            .child(setting(
                "A setting",
                Some("With a line of detail under the title"),
                switch("setting-switch", self.switches[1], false, theme).on_click(cx.listener(|this, _, _, cx| {
                    this.switches[1] = !this.switches[1];
                    cx.notify();
                })),
                theme,
            ))
            .child(setting("No detail", None, button("setting-button", "Change", Variant::Secondary, Size::Small, theme), theme));
        page(
            "Choices",
            "switch, checkbox, pills, Select, slider, settings rows, chips",
            vec![
                section("Switch", None, specimen("On, off, disabled on, disabled off", switches, theme)).into_any_element(),
                section("Checkbox", None, specimen("Primary, destructive, series 2", checks, theme)).into_any_element(),
                section("Pills", None, div().flex().child(span)).into_any_element(),
                section("Select", None, selects).into_any_element(),
                section("Slider", None, sliders).into_any_element(),
                section("Setting rows", None, rows).into_any_element(),
                section("Chips and swatches", None, div().flex().flex_col().gap_4().child(chips).child(swatches))
                    .into_any_element(),
            ],
            theme,
        )
    }

    fn feedback(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        let nudge = |id: &'static str, by: f64, glyph: &'static str| {
            let this = this.clone();
            icon_button(id, glyph, theme).on_click(move |_, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.percent = (this.percent + by).clamp(0., 100.);
                    cx.notify();
                });
            })
        };
        let meters = div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(nudge("less", -12., "minus"))
                    .child(div().w(px(48.)).text_center().child(format!("{:.0}%", self.percent)))
                    .child(nudge("more", 12., "plus")),
            )
            .child(specimen("meter, 6px", meter("m6", self.percent, 6., theme), theme))
            .child(specimen("meter, 10px", meter("m10", self.percent, 10., theme), theme))
            .child(specimen(
                "dial",
                div().flex().gap_6().child(dial("d1", self.percent, 96., 22., theme)).child(dial("d2", self.percent, 56., 14., theme)),
                theme,
            ));
        page(
            "Feedback",
            "problem, notice, pending, meter, dial, steps",
            vec![
                section("Problem", None, problem("Something went wrong. This is how errors read inline.", theme))
                    .into_any_element(),
                section("Notice", None, notice("circle-exclamation", "A quiet note that explains something nearby.", theme))
                    .into_any_element(),
                section("Pending", None, pending("pending", "Loading something…", theme)).into_any_element(),
                section("Meters", None, meters).into_any_element(),
                section("Steps", None, self.steps(theme, cx)).into_any_element(),
            ],
            theme,
        )
    }

    fn steps(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let names = ["Account", "Network", "Disks", "Finish"];
        let this = cx.entity().downgrade();
        let pick = pills(
            "step",
            self.step,
            &[(0, "1"), (1, "2"), (2, "3"), (3, "4")],
            theme,
            move |step, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.step = step;
                    cx.notify();
                });
            },
        );
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(div().flex().child(pick))
            .child(specimen("Four steps", steps(&names, self.step, theme), theme))
            .child(specimen("Three steps show every name", steps(&names[..3], self.step.min(2), theme), theme))
            .into_any_element()
    }

    fn data(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let now = jiff::Timestamp::now().as_millisecond() as f64;
        let wave = |phase: f64, scale: f64| (0..60).map(|i| ((i as f64 / 6.0 + phase).sin() * 0.5 + 0.5) * scale + 5.).collect::<Vec<_>>();
        let this = cx.entity().downgrade();
        let chart = Chart {
            id: "chart",
            times: (0..60).map(|i| now - (59 - i) as f64 * 60_000.).collect(),
            series: vec![
                Series { name: "Primary", values: wave(0., 60.), color: theme.primary },
                Series { name: "Series 2", values: wave(2., 30.), color: theme.series_2 },
            ],
            step: 60.,
            max: Some(100.),
            floor: 0.,
            large: true,
            format: |v| format!("{v:.0}%"),
        }
        .render(
            self.hover,
            std::rc::Rc::new(move |at, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.hover = at;
                    cx.notify();
                });
            }),
            theme,
        );
        let card = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_4()
            .rounded_2xl()
            .bg(theme.card)
            .child(label("Card label", theme))
            .child(big("42%"))
            .child(div().h(px(40.)).child(sparkline(wave(1., 50.), theme)));
        page(
            "Data",
            "Chart, sparkline, big numbers, facts, cards",
            vec![
                section("Chart", None, chart).into_any_element(),
                section("Card", None, div().w(px(280.)).child(card)).into_any_element(),
                section(
                    "Facts",
                    None,
                    facts(
                        vec![
                            ("Name", "innos".into()),
                            ("Version", "1.0.0".into()),
                            ("A longer label", "Values sit in a second column".into()),
                        ],
                        theme,
                    ),
                )
                .into_any_element(),
                section("QR code", None, qr("https://innatical.com", 160., theme)).into_any_element(),
            ],
            theme,
        )
    }

    fn type_page(&self, theme: &Theme, cx: &Context<Self>) -> AnyElement {
        let mut displays = div().flex().flex_col().gap_3();
        for (size, line) in [(60., 60.), (30., 37.5), (24., 30.), (18., 24.)] {
            displays = displays.child(specimen(
                SharedString::from(format!("display({size}, {line})")),
                display(size, line).child("Display type"),
                theme,
            ));
        }
        let body = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(specimen("Section title, 18 semibold", div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).child("Section title"), theme))
            .child(specimen("Appearance heading, 16 medium", div().text_size(px(16.)).font_weight(FontWeight::MEDIUM).child("Heading"), theme))
            .child(specimen("Body", div().child("The quick brown fox jumps over the lazy dog."), theme))
            .child(specimen("parts::label", label("Label text", theme), theme))
            .child(specimen("Mist, 14", div().text_size(px(14.)).text_color(theme.mist).child("Secondary detail"), theme));
        let side = div()
            .flex()
            .flex_col()
            .gap_1()
            .w(px(176.))
            .child(sidebar_heading("Heading", true, theme))
            .child(sidebar_item("Current", "house", true, theme))
            .child(sidebar_item("Other", "gear", false, theme))
            .child(nav_item(cx.entity_id(), "Nav item", "list", false, theme, cx));
        page(
            "Type",
            "display, labels, sidebar items",
            vec![
                section("Display", None, displays).into_any_element(),
                section("Text", None, body).into_any_element(),
                section("Sidebar", None, side).into_any_element(),
            ],
            theme,
        )
    }

    fn menus(&self, theme: &Theme) -> AnyElement {
        let context = button("open-menu", "Open a menu", Variant::Secondary, Size::Default, theme).on_click(
            |event: &ClickEvent, _, cx| {
                context_menu::show(
                    event.position(),
                    vec![
                        menu::item("Open", |_, _| {}).shortcut("⌘O"),
                        menu::item("Rename", |_, _| {}),
                        menu::item("Show hidden", |_, _| {}).checked(true),
                        menu::Item::Separator,
                        menu::item("Delete", |_, _| {}).destructive(),
                    ],
                    cx,
                )
            },
        );
        let ask = button("open-ask", "Ask dialog", Variant::Secondary, Size::Default, theme).on_click(|_, _, cx| {
            dialog::ask(
                "Ask something?",
                "This is the standard dialog with a primary action.",
                "Continue",
                Variant::Primary,
                |_, _| {},
                cx,
            )
        });
        let confirm = button("open-confirm", "Confirm dialog", Variant::Destructive, Size::Default, theme).on_click(
            |_, _, cx| {
                dialog::confirm("Delete this?", "Destructive confirmations look like this.", "Delete", |_, _| {}, cx)
            },
        );
        let typed = button("open-typed", "Typed dialog", Variant::Destructive, Size::Default, theme).on_click(
            |_, _, cx| {
                crate::confirm::typed("Delete acme?", "What can't be undone asks for its name.", "acme", "Delete", |_, _| {}, cx)
            },
        );
        page(
            "Menus",
            "context_menu and dialog",
            vec![section("Overlays", None, div().flex().flex_wrap().gap_3().child(context).child(ask).child(confirm).child(typed))
                .into_any_element()],
            theme,
        )
    }

    fn colors(&self, theme: &Theme) -> AnyElement {
        let tokens: [(&str, Color); 26] = [
            ("accent.color", theme.accent.color),
            ("accent.soft", theme.accent.soft),
            ("accent.dark", theme.accent.dark),
            ("accent.light", theme.accent.light),
            ("foreground", theme.foreground),
            ("mist", theme.mist),
            ("background", theme.background),
            ("surface", theme.surface),
            ("frost", theme.frost),
            ("panel", theme.panel),
            ("sheet", theme.sheet),
            ("raised", theme.raised),
            ("line", theme.line),
            ("card_surface", theme.card_surface),
            ("card", theme.card),
            ("card_hover", theme.card_hover),
            ("hover", theme.hover),
            ("field", theme.field),
            ("border", theme.border),
            ("outline", theme.outline),
            ("destructive", theme.destructive),
            ("series_2", theme.series_2),
            ("primary", theme.primary),
            ("wall", theme.wall),
            ("chip_foreground", theme.chip_foreground),
            ("chip_muted", theme.chip_muted),
        ];
        let mut grid = div().grid().grid_cols(3).gap_3();
        for (name, color) in tokens {
            grid = grid.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .size(px(40.))
                            .flex_none()
                            .rounded_xl()
                            .border_1()
                            .border_color(theme.foreground.alpha(0.1))
                            .bg(color),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .child(div().text_size(px(14.)).font_weight(FontWeight::MEDIUM).child(name))
                            .child(div().text_size(px(12.)).text_color(theme.mist).child(color.css())),
                    ),
            );
        }
        page("Colors", "Every Theme token for the current accent and mode", vec![grid.into_any_element()], theme)
    }

    fn icons(&self, theme: &Theme, cx: &Context<Self>) -> AnyElement {
        let query = self.filter.read(cx).value().to_lowercase();
        let mut grid = div().grid().grid_cols(4).gap_2();
        for name in icon_set::names().into_iter().filter(|name| name.contains(query.as_str())) {
            grid = grid.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .p_2()
                    .rounded_xl()
                    .min_w_0()
                    .child(icon(&name).size_4().flex_none().text_color(theme.foreground))
                    .child(div().text_size(px(13.)).text_color(theme.mist).truncate().child(name)),
            );
        }
        page(
            "Icons",
            "From icons.txt and solid.txt. icon_at draws them at any thickness",
            vec![div().max_w(px(320.)).child(self.filter.clone()).into_any_element(), grid.into_any_element()],
            theme,
        )
    }
}

fn theme_controls(theme: &Theme) -> impl IntoElement {
    let accent = theme.accent;
    let mode = pills("mode", theme.dark, &[(false, "Light"), (true, "Dark")], theme, move |dark, _, cx| {
        crate::theme::set(Theme::new(accent, dark), cx);
        cx.refresh_windows();
    });
    let dark = theme.dark;
    let mut dots = div().flex().items_center().gap_1();
    for (id, _, preset) in ACCENTS {
        let on = preset == accent;
        dots = dots.child(
            div()
                .id(SharedString::from(format!("theme-{id}")))
                .size(px(22.))
                .p(px(2.))
                .rounded_full()
                .border_2()
                .border_color(if on { theme.foreground } else { theme.foreground.alpha(0.) })
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    crate::theme::set(Theme::new(preset, dark), cx);
                    cx.refresh_windows();
                })
                .child(div().size_full().rounded_full().bg(preset.color)),
        );
    }
    div().flex().flex_none().items_center().gap_3().child(dots).child(mode)
}

fn specimen(name: impl Into<SharedString>, body: impl IntoElement, theme: &Theme) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(div().text_size(px(13.)).text_color(theme.mist).child(name.into()))
        .child(body)
}

fn page(title: &'static str, detail: &'static str, sections: Vec<AnyElement>, theme: &Theme) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap_10()
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_start()
                        .justify_between()
                        .gap_4()
                        .child(display(30., 37.5).child(title))
                        .child(theme_controls(theme)),
                )
                .child(div().text_color(theme.mist).child(detail)),
        )
        .children(sections)
        .into_any_element()
}

impl Render for Gallery {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let nav = PAGES
            .into_iter()
            .map(|(page, name, glyph)| {
                nav_item(cx.entity_id(), name, glyph, self.page == page, &theme, cx)
                    .on_click(cx.listener(move |this, _, _, cx| this.go(page, cx)))
                    .into_any_element()
            })
            .collect();
        let body = match self.page {
            Page::Buttons => self.buttons(&theme),
            Page::Inputs => self.inputs(&theme, cx),
            Page::Choices => self.choices(&theme, window, cx),
            Page::Feedback => self.feedback(&theme, cx),
            Page::Data => self.data(&theme, cx),
            Page::Type => self.type_page(&theme, cx),
            Page::Menus => self.menus(&theme),
            Page::Colors => self.colors(&theme),
            Page::Icons => self.icons(&theme, cx),
        };
        div().flex().flex_col().flex_grow(1.).child(split_with(cx.entity_id(), "gallery", nav, body, false, &theme, cx))
    }
}

pub struct GalleryPreview {
    gallery: Entity<Gallery>,
    dialogs: Entity<Dialogs>,
    menus: Entity<context_menu::ContextMenus>,
}

impl GalleryPreview {
    pub fn new(start: Option<&str>, cx: &mut Context<Self>) -> Self {
        let dialogs = cx.new(|_| Dialogs::default());
        dialog::register(&dialogs, cx);
        let menus = cx.new(|_| context_menu::ContextMenus::default());
        context_menu::register(&menus, cx);
        let gallery = cx.new(Gallery::new);
        if let Some((page, ..)) = start.and_then(|s| PAGES.iter().find(|(_, name, _)| name.eq_ignore_ascii_case(s))) {
            gallery.update(cx, |gallery, _| gallery.page = *page);
        }
        Self { gallery, dialogs, menus }
    }
}

impl Render for GalleryPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        div()
            .size_full()
            .relative()
            .font_family(FONT)
            .bg(theme.panel)
            .text_color(theme.foreground)
            .child(
                div()
                    .id("gallery-scroll")
                    .absolute()
                    .inset_0()
                    .overflow_y_scroll()
                    .px_6()
                    .pt_6()
                    .flex()
                    .flex_col()
                    .child(self.gallery.clone()),
            )
            .child(div().absolute().inset_0().child(self.menus.clone()))
            .child(div().absolute().inset_0().child(self.dialogs.clone()))
    }
}
