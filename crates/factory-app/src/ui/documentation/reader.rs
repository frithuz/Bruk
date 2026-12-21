use factory_manual::{Heading, Page};
use factory_ui_common::controls::button;
use nsh_base::{
    text_view,
    text_view::{
        Block, Document, MarkdownOptions, Parser, TextViewCodeAction, TextViewLinkPressEvent,
        TextViewLinks,
    },
};
use nsh_core::prelude::*;

use super::{Location, Visit, guides, navigate, palette};

/// A guide page removed by a module update or removal, while open or in history.
fn unavailable() -> impl IntoElement {
    view()
        .test_id("docs-unavailable")
        .flex_1()
        .items_center()
        .justify_center()
        .gap(px(12.))
        .p(px(24.))
        .child(
            text("This page is unavailable. The module that added it was removed or no longer includes it.")
                .text_size(px(13.5))
                .text_color(palette::text_secondary()),
        )
        .child(
            button()
                .test_id("docs-return")
                .accessibility_label("Return to the Manual")
                .on_press(|| navigate(Location::default()))
                .h(px(28.))
                .px(px(12.))
                .rounded(px(6.))
                .items_center()
                .justify_center()
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .focus_visible(|s| s.border_color(palette::link_blue()))
                .child(text("Return to the Manual").text_size(px(12.5))),
        )
}

fn parse(source: &str) -> Document {
    Parser::new()
        .options(MarkdownOptions {
            images: false,
            html: false,
            math: false,
            ..Default::default()
        })
        .markdown(source)
}

/// The catalog owns the boundaries and IDs, including explicit IDs on repeated headings.
/// Use each heading's own bytes, since its section also includes its children's text.
fn group(page: &Page, heading: &Heading) -> Document {
    let mut document = parse(&page.display_markdown(heading));
    for block in &mut document.blocks {
        if let Block::CodeBlock(code) = block {
            // Native Shell drops the final line break. Its Copy button takes this
            // string verbatim, so keep that break when it is in the original fence.
            if page.fences.iter().any(|(_, span)| {
                heading.own.contains(&span.start)
                    && page.markdown[span.clone()].strip_suffix('\n') == Some(&code.code)
            }) {
                code.code.push('\n');
            }
        }
    }
    document
}

pub(super) fn reader(target: Memo<Visit>, follow: fn(&Page, &str)) -> impl IntoElement {
    let id = computed(move || target.with(|v| v.location.page.clone()));

    dynamic(move || {
        let catalog = guides::catalog();
        let Some(page) = catalog.page(&id.get()) else {
            return unavailable().into_element();
        };
        let article_id = page.id.clone();
        let viewport = element_ref();
        let ready = signal(false);
        let mut article = view()
            .on_layout(move |_: &Bounds<Points>| ready.set(true))
            .min_w(px(0.))
            .p(px(24.))
            .gap(px(20.));
        if let Some(source) = guides::source(page) {
            article = article.child(
                text(source)
                    .test_id("docs-module")
                    .text_size(px(12.))
                    .text_color(palette::text_muted()),
            );
        }
        let mut anchors = Vec::new();
        for heading in &page.headings {
            let anchor = element_ref();
            anchors.push((heading.id.clone(), anchor));
            let source = page.id.clone();
            let document = group(page, heading);
            article = article.child(
                view()
                    .element_ref(&anchor)
                    .test_id(&format!("docs-heading-{}", heading.id))
                    .min_w(px(0.))
                    .child(
                        text_view()
                            .document(move || Some(document.clone()))
                            .selectable(true)
                            .code_block_actions(|| {
                                vec![TextViewCodeAction::new("copy").with_label("Copy code")]
                            })
                            .links(TextViewLinks::Report)
                            .on_link_press(move |event: &TextViewLinkPressEvent| {
                                if let Some(page) = guides::catalog().page(&source) {
                                    follow(page, &event.url)
                                }
                            }),
                    ),
            );
        }

        // Layout unlocks the first reveal. Thereafter only a navigation request
        // repositions the article, even if resizing reflows every paragraph.
        effect(move || {
            if !ready.get() {
                return;
            }
            let requested = target.get();
            if let Some(offset) = requested.position.get() {
                viewport.scroll_to(point(px(0.), offset), false);
            } else if let Some((_, anchor)) = anchors
                .iter()
                .find(|(id, _)| Some(id) == requested.location.section.as_ref())
            {
                anchor.reveal(nsh_core::RevealOptions::default().animated(false));
            } else {
                viewport.scroll_to(point(px(0.), px(0.)), false);
            }
        });

        scroll()
            .on_scroll(move |event: &ScrollEvent| {
                target.with_untracked(|visit| {
                    if visit.location.page == article_id {
                        visit.position.set(Some(event.offset.y));
                    }
                });
            })
            .element_ref(&viewport)
            .test_id("docs-article")
            .flex_1()
            .min_w(px(0.))
            .min_h(px(0.))
            .child(article)
            .into_element()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_groups_keep_tables_and_verbatim_examples() {
        let index = factory_manual::page("index").unwrap();
        for id in ["using-bruk", "building-on-bruk"] {
            assert!(
                group(index, index.heading(id).unwrap())
                    .blocks
                    .iter()
                    .any(|b| matches!(b, Block::Table(_)))
            );
        }
        let page = factory_manual::page("workflows/statecharts").unwrap();
        let approval = group(page, page.heading("approval-and-waiting-cycles").unwrap());
        assert!(approval.blocks.iter().any(
            |b| matches!(b, Block::CodeBlock(c) if c.code.lines().any(|line| line == "id: revision"))
        ));
        let yaml = page
            .fences
            .iter()
            .map(|(_, span)| &page.markdown[span.clone()])
            .find(|s| s.contains("id: retry-check"))
            .unwrap();
        let retry = group(page, page.heading("failure-and-bounded-retries").unwrap());
        assert!(
            retry
                .blocks
                .iter()
                .any(|b| matches!(b, Block::CodeBlock(c) if !c.wrap && c.code == yaml))
        );
        for page in factory_manual::PAGES.iter() {
            for heading in &page.headings {
                let doc = group(page, heading);
                assert!(
                    matches!(doc.blocks.first(), Some(Block::Heading { level, .. }) if *level == heading.level),
                    "{}#{}",
                    page.id,
                    heading.id
                );
            }
        }
    }

    #[test]
    fn images_are_alt_text_and_commands_are_only_code() {
        let doc = parse(
            "![diagram](https://example.com/pixel)\n\n<img src='file:///private'> $x$\n\n```sh\nexit 1\n```",
        );
        assert_eq!(
            doc.plain_text(),
            "diagram\n\n<img src='file:///private'> $x$\n\nexit 1"
        );
        assert!(!format!("{doc:?}").contains("https://"));
    }

    #[component]
    fn ReaderFixture() -> impl IntoElement {
        let section = signal("approval-and-waiting-cycles");
        let target = computed(move || Visit {
            location: super::super::Location {
                page: "workflows/statecharts".into(),
                section: Some(section.get().to_owned()),
            },
            ..Default::default()
        });
        view()
            .flex_1()
            .child(
                factory_ui_common::controls::button()
                    .test_id("jump")
                    .h(px(32.))
                    .on_press(move || section.set("notes-and-payloads"))
                    .child(text("Jump")),
            )
            .child(reader(target, |_, _| {}))
    }

    #[test]
    fn reveal_after_layout_and_again_on_the_same_page() {
        let mut config =
            nsh_engine::EngineConfig::new(nsh_testing::windowed_root::<ReaderFixture>());
        config.viewport = Size::new(px(440.), px(420.));
        let mut app = nsh_testing::Headless::start(config).unwrap();
        let visible = |id: &str| {
            let name = format!("docs-heading-{id}");
            move |s: &nsh_testing::Screen| {
                s.layout_nodes().iter().any(|n| {
                    n.test_id.as_deref() == Some(&name)
                        && (20.0..410.0).contains(&n.bounds.origin.y.0)
                })
            }
        };
        app.wait_until(
            "approval",
            std::time::Duration::from_secs(3),
            visible("approval-and-waiting-cycles"),
        )
        .unwrap();
        app.press("id:jump").unwrap();
        app.wait_until(
            "last heading",
            std::time::Duration::from_secs(3),
            visible("notes-and-payloads"),
        )
        .unwrap();
        assert!(
            app.screen()
                .matches("id:docs-heading-authoring-a-workflow")
                .unwrap()
        );
    }
}
