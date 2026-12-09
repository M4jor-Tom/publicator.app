//! The retired web UI's look: dark page, #111 header, #2a2a2a cards in a fluid
//! grid, browser-grey full-width buttons and white fields.
use super::Message;
use iced::{
    Background, Border, Color, ContentFit, Element, Event, Font, Length, Rectangle, Renderer, Size,
    Task, Theme,
    advanced::{Clipboard, Layout, Shell, Widget, layout, mouse, renderer, widget::Tree},
    color, font,
    keyboard::{self, Key, Modifiers, key::Named},
    theme::Palette,
    widget::{
        Button, Container, button, container, grid, image, pick_list, sensor, text, text_editor,
        text_input,
    },
};
use std::path::Path;

pub const ACCENT: Color = color!(0x88aacc);
pub const WARNING: Color = color!(0xe0a800);
pub const ERROR: Color = color!(0xff9090);
pub const MUTED: Color = color!(0x888888);
pub const TODAY: Color = color!(0x4caf50);
pub(super) const EVENT_OUTLINE: Color = color!(0x2196f3);
/// The outline of a Calendar card whose placement the last move changed, and its caption.
pub const MOVED: Color = color!(0xc06cff);
/// An unlocked Calendar card's lock toggle: neither the lock badge's grey nor a state's colour.
pub(super) const UNLOCKED: Color = color!(0xa89878);
/// While a Calendar card is dragged: a card it can drop on is outlined, a day or free place it
/// can drop on is filled, and the one under the pointer is filled brighter.
pub(super) const DROP: Color = color!(0x26c6da);
pub(super) const DROP_FILL: Color = color!(0x203c40);
pub(super) const DROP_OVER: Color = color!(0x2e6670);
/// While a Calendar card is dragged: a card (outline) or past day (fill) it cannot drop on.
pub(super) const REFUSED: Color = color!(0x8a3a3a);
pub(super) const REFUSED_FILL: Color = color!(0x2e1c1c);
const CONTROL: Color = color!(0xe9e9ed);
const CONTROL_PRESSED: Color = color!(0xd0d0d7);
const CONTROL_BORDER: Color = color!(0x8f8f9d);
pub const BOLD: Font = Font {
    weight: font::Weight::Bold,
    ..Font::DEFAULT
};

/// Fluid grid cell bound; cells shrink to ~3/4 of it, like CSS `minmax(280px, 1fr)`.
const CARD_WIDTH: f32 = 360.0;
const GAP: f32 = 16.0;

pub fn theme() -> Theme {
    // ponytail: primary is the browser's button grey, so every default button matches the web UI.
    Theme::custom(
        "Publicator",
        Palette {
            background: color!(0x1a1a1a),
            text: color!(0xeeeeee),
            primary: CONTROL,
            success: TODAY,
            warning: WARNING,
            danger: ERROR,
        },
    )
}

/// Cards in a responsive grid, as many columns as fit.
pub fn cards<'a>(children: Vec<Element<'a, Message>>) -> Element<'a, Message> {
    grid(children)
        .fluid(CARD_WIDTH)
        .spacing(GAP)
        .height(grid::Sizing::EvenlyDistribute(Length::Shrink))
        .into()
}

/// Cards stacked one per full-width row.
pub fn rows<'a>(children: Vec<Element<'a, Message>>) -> Element<'a, Message> {
    iced::widget::Column::with_children(children)
        .spacing(8)
        .width(Length::Fill)
        .into()
}

pub fn card<'a>(content: impl Into<Element<'a, Message>>) -> Container<'a, Message> {
    container(content)
        .padding(12)
        .width(Length::Fill)
        .style(|_| boxed(color!(0x2a2a2a), Border::default().rounded(8)))
}

/// A thumbnail at most `height` tall, or the reason it is missing. A pending placeholder
/// reports, under preview `key`, when it comes within one thumbnail of the visible list: the
/// rendered layout decides what loads, at any window size, row height or scroll jump.
/// A thumbnail of a known `original` opens it in the viewer.
pub fn art<'a>(
    preview: Option<&Option<Result<std::path::PathBuf, String>>>,
    original: Option<&Path>,
    missing: bool,
    height: f32,
    key: &str,
    publication: Option<&str>,
) -> Element<'a, Message> {
    match preview {
        Some(Some(Ok(path))) => match original {
            Some(original) => opens(thumbnail(path, height), original, path, publication),
            None => thumbnail(path, height),
        },
        Some(Some(Err(_))) if missing => text("Artwork missing").color(MUTED).into(),
        Some(Some(Err(error))) => text(format!("Preview unavailable: {error}"))
            .color(MUTED)
            .into(),
        _ => placeholder(height, key),
    }
}

fn placeholder<'a>(height: f32, key: &str) -> Element<'a, Message> {
    let report = {
        let key = key.to_owned();
        move |shown| Message::PreviewShown {
            key: key.clone(),
            shown,
        }
    };
    sensor(text("Loading preview…").color(MUTED))
        .on_hide(report(false))
        .on_show(move |_| report(true))
        .anticipate(height)
        .key(key.to_owned())
        .into()
}

/// Like the web's `max-width: 100%; max-height`: scaled down to fit, never up.
fn thumbnail<'a>(path: &Path, height: f32) -> Element<'a, Message> {
    container(
        image(image::Handle::from_path(path))
            .expand(true)
            .content_fit(ContentFit::ScaleDown),
    )
    .max_height(height)
    .into()
}

/// `content` showing `thumb` of `original` opens the viewer on press.
pub fn opens<'a>(
    content: impl Into<Element<'a, Message>>,
    original: &Path,
    thumb: &Path,
    publication: Option<&str>,
) -> Element<'a, Message> {
    iced::widget::mouse_area(content)
        .on_press(Message::OpenViewer {
            path: viewer_file(original, thumb),
            publication: publication.map(str::to_owned),
        })
        .into()
}

/// The file the viewer shows: the original, or its cached thumbnail for a video the image
/// widget cannot decode.
pub fn viewer_file(original: &Path, thumb: &Path) -> std::path::PathBuf {
    let video = original
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("mp4"));
    if video { thumb } else { original }.to_path_buf()
}

/// A full-width button, as the web cards stretched theirs.
pub fn wide<'a>(label: impl text::IntoFragment<'a>) -> Button<'a, Message> {
    button(text(label).center().width(Length::Fill)).width(Length::Fill)
}

/// A delete confirmation banner: the prompt wraps, inside a digest-style name too, so a long
/// path never pushes the buttons out of the window or runs under them.
pub fn confirmation<'a>(prompt: String, confirm: Message, cancel: Message) -> Element<'a, Message> {
    container(
        iced::widget::row![
            text(prompt)
                .wrapping(text::Wrapping::WordOrGlyph)
                .width(Length::Fill),
            button("Confirm delete").on_press(confirm),
            button("Cancel").on_press(cancel)
        ]
        .spacing(8)
        .align_y(iced::Alignment::Center),
    )
    .padding(8)
    .width(Length::Fill)
    .style(notice)
    .into()
}

pub fn warning<'a>(content: impl text::IntoFragment<'a>) -> Element<'a, Message> {
    text(content).color(WARNING).into()
}

fn boxed(background: Color, border: Border) -> container::Style {
    container::Style {
        background: Some(background.into()),
        border,
        ..container::Style::default()
    }
}

pub fn header(_: &Theme) -> container::Style {
    boxed(color!(0x111111), Border::default())
}

const VIEWER_SCROLL: &str = "art viewer";

pub(super) fn scroll_viewer(key: Named, modifiers: Modifiers, height: f32) -> Task<Message> {
    use iced::widget::operation::{AbsoluteOffset, RelativeOffset, scroll_by, snap_to};

    let page = (height - 32.0).max(1.0);
    let y = match (key, modifiers) {
        (Named::ArrowDown, Modifiers::NONE) => 80.0,
        (Named::ArrowUp, Modifiers::NONE) => -80.0,
        (Named::PageDown | Named::Space, Modifiers::NONE) => page,
        (Named::PageUp, Modifiers::NONE) | (Named::Space, Modifiers::SHIFT) => -page,
        (Named::Home, Modifiers::NONE) => return snap_to(VIEWER_SCROLL, RelativeOffset::START),
        (Named::End, Modifiers::NONE) => return snap_to(VIEWER_SCROLL, RelativeOffset::END),
        _ => return Task::none(),
    };
    scroll_by(VIEWER_SCROLL, AbsoluteOffset { x: 0.0, y })
}

/// The viewer's top layer owns keyboard input even when the pointer is outside the window.
struct ViewerKeys;

impl Widget<Message, Theme, Renderer> for ViewerKeys {
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(&mut self, _: &mut Tree, _: &Renderer, limits: &layout::Limits) -> layout::Node {
        layout::Node::new(limits.max())
    }

    fn draw(
        &self,
        _: &Tree,
        _: &mut Renderer,
        _: &Theme,
        _: &renderer::Style,
        _: Layout<'_>,
        _: mouse::Cursor,
        _: &Rectangle,
    ) {
    }

    fn update(
        &mut self,
        _: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        _: mouse::Cursor,
        _: &Renderer,
        _: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _: &Rectangle,
    ) {
        let Event::Keyboard(event) = event else {
            return;
        };
        shell.capture_event();
        if let keyboard::Event::KeyPressed {
            key: Key::Named(key),
            modifiers,
            ..
        } = event
        {
            shell.publish(Message::ViewerKey(*key, *modifiers, layout.bounds().height));
        }
    }
}

pub(super) fn art_viewer<'a>(path: &Path, description: Option<&'a str>) -> Element<'a, Message> {
    use iced::widget::{column, mouse_area, responsive, scrollable};

    let handle = image::Handle::from_path(path);
    let content = responsive(move |size| {
        let image = container(image(handle.clone()).content_fit(ContentFit::ScaleDown))
            .width(Length::Fill)
            .height(size.height)
            .center_x(Length::Fill)
            .center_y(size.height);
        let mut body = column![image];
        if let Some(description) = description {
            let description = column![
                text("Description").font(BOLD),
                text(description).wrapping(text::Wrapping::WordOrGlyph),
            ]
            .spacing(12)
            .max_width(880);
            body = body.push(
                container(description)
                    .width(Length::Fill)
                    .center_x(Length::Fill)
                    .padding([16, 28]),
            );
        }
        mouse_area(
            container(
                scrollable(body)
                    .id(VIEWER_SCROLL)
                    .width(Length::Fill)
                    .height(Length::Fill),
            )
            .style(|_| boxed(Color::BLACK, Border::default())),
        )
        .on_press(Message::CloseViewer)
        // A wheel event unhandled by the viewer's scrollable (including at its ends) stops here.
        .on_scroll(|_| Message::ViewerWheel)
        .into()
    });
    iced::widget::stack![content, Element::new(ViewerKeys)].into()
}

/// A bordered table cell (Publish).
pub fn cell(_: &Theme) -> container::Style {
    container::Style {
        border: Border::default().width(1).color(color!(0x555555)),
        ..container::Style::default()
    }
}

/// The active generation's label: the only accent-filled box on a Describe card.
pub fn active(_: &Theme) -> container::Style {
    container::Style {
        text_color: Some(color!(0x111111)),
        ..boxed(ACCENT, Border::default().rounded(3))
    }
}

/// The amber banner: lineage hints, nearest prompts, pending confirmations.
pub fn notice(_: &Theme) -> container::Style {
    container::Style {
        text_color: Some(color!(0x7a5b00)),
        ..boxed(
            color!(0xfff3cd),
            Border::default().rounded(3).width(1).color(WARNING),
        )
    }
}

pub fn prompt_exact(_: &Theme) -> container::Style {
    container::Style {
        text_color: Some(color!(0x2c4a2c)),
        ..boxed(color!(0xeef4ee), Border::default().rounded(3))
    }
}

pub fn prompt_text(_: &Theme) -> container::Style {
    container::Style {
        text_color: Some(color!(0x222222)),
        ..boxed(color!(0xf7f7f7), Border::default().rounded(3))
    }
}

/// A day cell; `fill` replaces its background while a drag shows what it accepts.
pub fn day(today: bool, fill: Option<Color>) -> impl Fn(&Theme) -> container::Style {
    move |_| {
        let border = if today {
            Border::default().width(2).color(TODAY)
        } else {
            Border::default().width(1).color(color!(0x333333))
        };
        boxed(fill.unwrap_or(color!(0x222222)), border)
    }
}

/// A free slot place's inside: the day's own background, unless a drag fills it.
pub fn free_place(fill: Option<Color>) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: fill.map(Background::Color),
        ..container::Style::default()
    }
}

/// The copy of a dragged Calendar card that follows the pointer.
pub fn drag_copy(_: &Theme) -> container::Style {
    boxed(
        color!(0x2a2a2a),
        Border::default().rounded(3).width(2).color(DROP),
    )
}

pub fn other_day(_: &Theme) -> container::Style {
    boxed(
        color!(0x1a1a1a),
        Border::default().width(1).color(color!(0x262626)),
    )
}

/// Browser buttons; the active tab or choice looks pressed and outlined.
pub fn tab(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme, status| {
        if !active {
            return button::primary(theme, status);
        }
        button::Style {
            background: Some(CONTROL_PRESSED.into()),
            border: Border::default().rounded(4).width(2).color(ACCENT),
            ..button::primary(theme, button::Status::Active)
        }
    }
}

/// Confirmed Calendar cards are outlined when upcoming and dimmed when past. Pending frames
/// are drawn separately over the button; an `outline` (focus, drop or move) replaces the frame
/// and a `fill` the background.
pub fn event(
    upcoming: bool,
    dashed: bool,
    outline: Option<Color>,
    fill: Option<Color>,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| button::Style {
        background: Some(
            fill.unwrap_or(if status == button::Status::Hovered {
                color!(0x333333)
            } else {
                color!(0x2a2a2a)
            })
            .into(),
        ),
        text_color: if upcoming || dashed {
            color!(0xcccccc)
        } else {
            color!(0x777777)
        },
        border: match outline {
            Some(color) => Border::default().rounded(3).width(2).color(color),
            None => Border::default()
                .rounded(3)
                .width(if upcoming && !dashed { 2 } else { 0 })
                .color(EVENT_OUTLINE),
        },
        ..button::Style::default()
    }
}

/// A Calendar badge outlined in its state's colour.
pub fn badge(color: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| {
        boxed(
            color!(0x1a1a1a),
            Border::default().rounded(2).width(1).color(color),
        )
    }
}

/// The Calendar's side panel: unlike a card's #2a2a2a, so card probes never take it for one.
pub fn panel(_: &Theme) -> container::Style {
    boxed(color!(0x242424), Border::default().rounded(8))
}

fn field_border(focused: bool) -> Border {
    Border::default()
        .rounded(4)
        .width(1)
        .color(if focused { ACCENT } else { CONTROL_BORDER })
}

pub fn input(_: &Theme, status: text_input::Status) -> text_input::Style {
    text_input::Style {
        background: Background::Color(if status == text_input::Status::Disabled {
            CONTROL
        } else {
            Color::WHITE
        }),
        border: field_border(matches!(status, text_input::Status::Focused { .. })),
        icon: Color::BLACK,
        placeholder: color!(0x6d6d6d),
        value: Color::BLACK,
        selection: color!(0xb3d4fc),
    }
}

pub fn editor(_: &Theme, status: text_editor::Status) -> text_editor::Style {
    text_editor::Style {
        background: Background::Color(Color::WHITE),
        border: field_border(matches!(status, text_editor::Status::Focused { .. })),
        placeholder: color!(0x6d6d6d),
        value: Color::BLACK,
        selection: color!(0xb3d4fc),
    }
}

/// A pick list's placeholder text.
pub const PLACEHOLDER: Color = color!(0x6d6d6d);

pub fn select(_: &Theme, status: pick_list::Status) -> pick_list::Style {
    pick_list::Style {
        text_color: Color::BLACK,
        placeholder_color: PLACEHOLDER,
        handle_color: Color::BLACK,
        background: Background::Color(if status == pick_list::Status::Hovered {
            CONTROL_PRESSED
        } else {
            CONTROL
        }),
        border: Border::default().rounded(4).width(1).color(CONTROL_BORDER),
    }
}

/// `select` without its own label, for a pick list whose label is drawn over it.
pub fn select_unlabelled(theme: &Theme, status: pick_list::Status) -> pick_list::Style {
    pick_list::Style {
        text_color: Color::TRANSPARENT,
        placeholder_color: Color::TRANSPARENT,
        ..select(theme, status)
    }
}
