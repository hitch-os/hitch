//! [`Reveal`]: draws its content shifted by an offset and faded into the page colour, without
//! touching layout. Moving things with padding made the page re-flow every frame (jitter, and
//! scrollbars that came and went); this only changes how the content is drawn. It wraps its
//! content the same way whether or not anything moves, so widget state (focus, scroll
//! position) is kept when an animation ends.

use iced::advanced::layout::{self, Layout};
use iced::advanced::widget::{self, Tree, Widget};
use iced::advanced::{Clipboard, Shell, mouse, overlay, renderer};
use iced::{Color, Element, Event, Length, Rectangle, Size, Transformation, Vector};

pub struct Reveal<'a, Message> {
    content: Element<'a, Message>,
    offset: Vector,
    /// 0 = fully shown, 1 = hidden under the veil.
    veil: f32,
    colour: Color,
}

/// Content at `t` of its way in (0 → 1): `offset` away at the start, faded into `colour`.
pub fn reveal<'a, Message: 'a>(
    t: f32,
    offset: Vector,
    colour: Color,
    content: impl Into<Element<'a, Message>>,
) -> Reveal<'a, Message> {
    let t = t.clamp(0.0, 1.0);
    Reveal {
        content: content.into(),
        offset: offset * (1.0 - t),
        veil: 1.0 - t,
        colour,
    }
}

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for Reveal<'_, Message> {
    fn tag(&self) -> widget::tree::Tag {
        self.content.as_widget().tag()
    }

    fn state(&self) -> widget::tree::State {
        self.content.as_widget().state()
    }

    fn children(&self) -> Vec<Tree> {
        self.content.as_widget().children()
    }

    fn diff(&self, tree: &mut Tree) {
        self.content.as_widget().diff(tree);
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn size_hint(&self) -> Size<Length> {
        self.content.as_widget().size_hint()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.content.as_widget_mut().layout(tree, renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn widget::Operation,
    ) {
        self.content
            .as_widget_mut()
            .operate(tree, layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        self.content.as_widget_mut().update(
            tree, event, layout, cursor, renderer, clipboard, shell, viewport,
        );
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        self.content
            .as_widget()
            .mouse_interaction(tree, layout, cursor, viewport, renderer)
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;
        let still = self.offset == Vector::ZERO && self.veil <= 0.001;
        if still {
            self.content
                .as_widget()
                .draw(tree, renderer, theme, style, layout, cursor, viewport);
            return;
        }
        let bounds = layout.bounds();
        // Shifted content is drawn as if the viewport moved the other way, so nothing that
        // enters the visible area is culled.
        let shifted_viewport = *viewport - self.offset;
        renderer.with_transformation(
            Transformation::translate(self.offset.x, self.offset.y),
            |r| {
                self.content.as_widget().draw(
                    tree,
                    r,
                    theme,
                    style,
                    layout,
                    cursor,
                    &shifted_viewport,
                );
            },
        );
        if self.veil > 0.001 {
            // In a layer of its own so it covers the text too (text draws after quads).
            let area = bounds + self.offset;
            renderer.with_layer(area.intersection(viewport).unwrap_or(area), |r| {
                r.fill_quad(
                    renderer::Quad {
                        bounds: area,
                        ..renderer::Quad::default()
                    },
                    Color {
                        a: self.colour.a * self.veil,
                        ..self.colour
                    },
                );
            });
        }
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, iced::Theme, iced::Renderer>> {
        self.content
            .as_widget_mut()
            .overlay(tree, layout, renderer, viewport, translation)
    }
}

impl<'a, Message: 'a> From<Reveal<'a, Message>> for Element<'a, Message> {
    fn from(r: Reveal<'a, Message>) -> Self {
        Element::new(r)
    }
}
