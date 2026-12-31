use std::{ops::Range, rc::Rc};

use gpui::{
    App, AppContext, Bounds, ClipboardItem, Context,ElementInputHandler, Entity, EntityInputHandler, FocusHandle, IntoElement,
    Pixels, Point, Styled, TextInputAction, TextInputConfiguration, UTF16Selection, Window, canvas,
};

/// Keyboards don't report a backspace in an empty field, so there's always this much to delete.
const PADDING: &str = "        ";
const LONGEST: usize = 256;

type OnType = Rc<dyn Fn(usize, &str, &mut Window, &mut App)>;
type OnPaste = Rc<dyn Fn(&str, &mut Window, &mut App)>;

/// Brings up a phone's keyboard for something that takes keys but isn't a text field, like the terminal.
/// Each edit arrives as how many characters to delete from the end, then what to type.
pub struct Typing {
    text: String,
    marked: String,
    action: TextInputAction,
    bounds: Bounds<Pixels>,
    on: OnType,
    on_paste: Option<OnPaste>,
}

impl Typing {
    pub fn new(
        action: TextInputAction,
        on: impl Fn(usize, &str, &mut Window, &mut App) + 'static,
        cx: &mut App,
    ) -> Entity<Self> {
        cx.new(|_| Self {
            text: PADDING.into(),
            marked: String::new(),
            action,
            bounds: Bounds::default(),
            on: Rc::new(on),
            on_paste: None,
        })
    }

    /// Handles pasted text apart from typed text.
    #[cfg(feature = "terminal")]
    pub fn on_paste(&mut self, paste: impl Fn(&str, &mut Window, &mut App) + 'static) {
        self.on_paste = Some(Rc::new(paste));
    }

    /// Takes typing over its parent while `focus` is focused. Only browsers need it: elsewhere, keys arrive as key presses.
    pub fn area(typing: &Entity<Self>, focus: &FocusHandle) -> impl IntoElement {
        let (typing, focus) = (typing.clone(), focus.clone());
        canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                if cfg!(target_family = "wasm") {
                    typing.update(cx, |typing, _| typing.bounds = bounds);
                    window.handle_input(&focus, ElementInputHandler::new(bounds, typing.clone()), cx);
                }
            },
        )
        .absolute()
        .inset_0()
    }

    fn length(&self) -> usize {
        self.text.encode_utf16().count()
    }

    /// Replaces a range of UTF-16 units, returning how many characters to delete from the end and what to type after.
    fn edit(&mut self, range: Option<Range<usize>>, new: &str) -> (usize, String) {
        let units: Vec<u16> = self.text.encode_utf16().collect();
        let range = range.unwrap_or(units.len()..units.len());
        let start = range.start.min(units.len());
        let end = range.end.clamp(start, units.len());
        let part = |units: &[u16]| String::from_utf16_lossy(units);
        let typed = format!("{new}{}", part(&units[end..]));
        let deleted = part(&units[start..]).chars().count();
        self.text = format!("{}{typed}", part(&units[..start]));
        if self.text.len() < PADDING.len() || self.text.len() > LONGEST {
            self.text = PADDING.into();
        }
        (deleted, typed)
    }
}

impl EntityInputHandler for Typing {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let units: Vec<u16> = self.text.encode_utf16().collect();
        let end = range.end.min(units.len());
        let range = range.start.min(end)..end;
        *adjusted = Some(range.clone());
        Some(String::from_utf16_lossy(&units[range]))
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        let end = self.length();
        Some(UTF16Selection { range: end..end, reversed: false })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let end = self.length();
        (!self.marked.is_empty()).then_some(end..end)
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.marked.clear();
    }

    fn paste(&mut self, item: ClipboardItem, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = item.text() else { return };
        match self.on_paste.clone() {
            Some(paste) => window.defer(cx, move |window, cx| paste(&text, window, cx)),
            None => self.replace_text_in_range(None, &text, window, cx),
        }
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked.clear();
        let (deleted, typed) = self.edit(range, text);
        let on = self.on.clone();
        window.defer(cx, move |window, cx| on(deleted, &typed, window, cx));
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
        self.marked = text.to_owned();
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(bounds)
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        self.bounds.contains(&point).then(|| self.length())
    }

    fn text_input_configuration(&mut self, _: &mut Window, _: &mut Context<Self>) -> TextInputConfiguration {
        TextInputConfiguration { input_action: self.action, ..Default::default() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typing() -> Typing {
        Typing {
            text: PADDING.into(),
            marked: String::new(),
            action: TextInputAction::Unspecified,
            bounds: Bounds::default(),
            on: Rc::new(|_, _, _, _| {}),
            on_paste: None,
        }
    }

    #[test]
    fn typing_and_deleting_at_the_end() {
        let mut typing = typing();
        assert_eq!(typing.edit(None, "ls"), (0, "ls".into()));
        assert_eq!(typing.edit(Some(9..10), ""), (1, "".into()));
        assert_eq!(typing.text, format!("{PADDING}l"));
    }

    #[test]
    fn a_backspace_always_has_something_to_delete() {
        let mut typing = typing();
        for _ in 0..20 {
            let end = typing.length();
            assert_eq!(typing.edit(Some(end - 1..end), ""), (1, "".into()));
        }
    }

    #[test]
    fn a_correction_retypes_what_follows_it() {
        let mut typing = typing();
        typing.edit(None, "teh 😀");
        assert_eq!(typing.edit(Some(8..11), "the"), (5, "the 😀".into()));
        assert_eq!(typing.text, format!("{PADDING}the 😀"));
    }
}
