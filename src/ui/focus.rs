//! Keyboard focus for Iced 0.14's mouse-only buttons and checkboxes.
use super::{Message, style};
use iced::{
    Border, Element, Event, Length, Rectangle, Renderer, Size, Theme,
    advanced::{
        Clipboard, Layout, Shell, Widget, layout, renderer,
        widget::{Operation, Tree, operation::Focusable, tree},
    },
    keyboard::{self, Key, key::Named},
    mouse,
    widget::{self, stack, text},
};

pub(super) fn button<'a>(
    label: impl text::IntoFragment<'a>,
    message: Option<Message>,
) -> Element<'a, Message> {
    let control = widget::button(text(label)).on_press_maybe(message.clone());
    target(control.into(), message)
}

pub(super) fn checkbox<'a>(
    checked: bool,
    label: impl Into<String>,
    message: Option<Message>,
) -> Element<'a, Message> {
    let control = widget::checkbox(checked)
        .label(label.into())
        .on_toggle_maybe(message.clone().map(|message| move |_| message.clone()));
    target(control.into(), message)
}

pub(super) fn target(
    control: Element<'_, Message>,
    message: Option<Message>,
) -> Element<'_, Message> {
    stack![control, Element::new(Target(message))].into()
}

struct Target(Option<Message>);

#[derive(Default)]
struct Focus(bool);

impl Focusable for Focus {
    fn is_focused(&self) -> bool {
        self.0
    }
    fn focus(&mut self) {
        self.0 = true;
    }
    fn unfocus(&mut self) {
        self.0 = false;
    }
}

impl Widget<Message, Theme, Renderer> for Target {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Focus>()
    }
    fn state(&self) -> tree::State {
        tree::State::new(Focus::default())
    }
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }
    fn layout(&mut self, _: &mut Tree, _: &Renderer, limits: &layout::Limits) -> layout::Node {
        layout::Node::new(limits.max())
    }
    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        _: &Renderer,
        operation: &mut dyn Operation,
    ) {
        let focus = tree.state.downcast_mut::<Focus>();
        if self.0.is_some() || focus.is_focused() {
            operation.focusable(None, layout.bounds(), focus);
        }
    }
    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        _: Layout<'_>,
        _: mouse::Cursor,
        _: &Renderer,
        _: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _: &Rectangle,
    ) {
        let focus = tree.state.downcast_mut::<Focus>();
        if matches!(event, Event::Mouse(mouse::Event::ButtonPressed(_))) {
            focus.unfocus();
        }
        if !focus.is_focused() {
            return;
        }
        if let Event::Keyboard(keyboard::Event::KeyPressed {
            key: Key::Named(key),
            modifiers,
            repeat: false,
            ..
        }) = event
            && modifiers.is_empty()
        {
            match key {
                Named::Space | Named::Enter => {
                    if let Some(message) = &self.0 {
                        shell.publish(message.clone());
                    }
                }
                Named::Escape => focus.unfocus(),
                _ => return,
            }
            shell.capture_event();
            shell.request_redraw();
        }
    }
    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        _: &Theme,
        _: &renderer::Style,
        layout: Layout<'_>,
        _: mouse::Cursor,
        _: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;
        if tree.state.downcast_ref::<Focus>().is_focused() {
            renderer.fill_quad(
                renderer::Quad {
                    bounds: layout.bounds(),
                    border: Border::default().color(style::ACCENT).width(2).rounded(3),
                    ..renderer::Quad::default()
                },
                iced::Color::TRANSPARENT,
            );
        }
    }
}

/// Scroll only the panel or publishing messages to reveal a newly focused control.
pub(super) fn reveal() -> iced::Task<Message> {
    use iced::advanced::widget::{
        Id, operate,
        operation::{Outcome, Scrollable},
    };
    use iced::widget::scrollable::AbsoluteOffset;
    #[derive(Default)]
    struct Reveal {
        scroll: Option<(Id, Rectangle, f32)>,
        movement: Option<(Id, AbsoluteOffset)>,
    }
    impl Operation<(Id, AbsoluteOffset)> for Reveal {
        fn scrollable(
            &mut self,
            id: Option<&Id>,
            bounds: Rectangle,
            _: Rectangle,
            translation: iced::Vector,
            _: &mut dyn Scrollable,
        ) {
            self.scroll = id
                .filter(|id| {
                    **id == Id::new(super::calendar::PANEL_SCROLL)
                        || **id == Id::new(super::publish::MESSAGES)
                })
                .map(|id| (id.clone(), bounds, translation.y));
        }
        fn focusable(&mut self, _: Option<&Id>, bounds: Rectangle, state: &mut dyn Focusable) {
            if state.is_focused()
                && let Some((id, viewport, translation)) = &self.scroll
            {
                let top = bounds.y - translation;
                let bottom = top + bounds.height;
                let y = if top < viewport.y {
                    top - viewport.y
                } else {
                    (bottom - viewport.y - viewport.height).max(0.0)
                };
                if y != 0.0 {
                    self.movement = Some((id.clone(), AbsoluteOffset { x: 0.0, y }));
                }
            }
        }
        fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<(Id, AbsoluteOffset)>)) {
            let scroll = self.scroll.clone();
            operate(self);
            self.scroll = scroll;
        }
        fn finish(&self) -> Outcome<(Id, AbsoluteOffset)> {
            self.movement.clone().map_or(Outcome::None, Outcome::Some)
        }
    }
    operate(Reveal::default()).then(|(id, offset)| iced::widget::operation::scroll_by(id, offset))
}
