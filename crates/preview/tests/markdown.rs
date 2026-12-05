use preview::markdown::{Align, Block, Inline, markdown};
use std::path::{Path, PathBuf};

fn t(s: &str) -> Inline {
    Inline::Text {
        s: s.into(),
        bold: false,
        italic: false,
        strike: false,
        code: false,
        link: None,
    }
}

fn styled(s: &str, bold: bool, italic: bool, strike: bool, code: bool) -> Inline {
    Inline::Text {
        s: s.into(),
        bold,
        italic,
        strike,
        code,
        link: None,
    }
}

fn md(s: &str) -> Vec<Block> {
    markdown(s, Path::new("/tmp/x"))
}

#[test]
fn headings_and_emphasis() {
    let got = md("# T\n\n**b** _i_ ~~s~~ `c`");
    assert_eq!(
        got,
        vec![
            Block::Heading {
                level: 1,
                content: vec![t("T")]
            },
            Block::Paragraph(vec![
                styled("b", true, false, false, false),
                t(" "),
                styled("i", false, true, false, false),
                t(" "),
                styled("s", false, false, true, false),
                t(" "),
                styled("c", false, false, false, true),
            ]),
        ]
    );
}

#[test]
fn task_list() {
    let got = md("- [x] done\n- [ ] todo");
    let Block::List { ordered, items, .. } = &got[0] else {
        panic!("{got:?}")
    };
    assert!(!ordered);
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].task, Some(true));
    assert_eq!(items[1].task, Some(false));
    assert_eq!(items[0].blocks, vec![Block::Paragraph(vec![t("done")])]);
}

#[test]
fn table_alignment() {
    let got = md("|a|b|\n|:-|-:|\n|1|2|");
    let Block::Table {
        align,
        header,
        rows,
    } = &got[0]
    else {
        panic!("{got:?}")
    };
    assert_eq!(align, &vec![Align::Left, Align::Right]);
    assert_eq!(header, &vec![vec![t("a")], vec![t("b")]]);
    assert_eq!(rows, &vec![vec![vec![t("1")], vec![t("2")]]]);
}

#[test]
fn footnote() {
    let got = md("x[^1]\n\n[^1]: note");
    assert!(matches!(&got[0], Block::Paragraph(v) if v.contains(&Inline::FootnoteRef("1".into()))));
    assert!(
        got.iter()
            .any(|b| matches!(b, Block::FootnoteDef { label, .. } if label == "1"))
    );
}

#[test]
fn code_block_lang() {
    let got = md("```rust\nfn main() {}\n```");
    assert_eq!(
        got,
        vec![Block::Code {
            lang: Some("rust".into()),
            text: "fn main() {}\n".into()
        }]
    );
}

#[test]
fn relative_image_resolves() {
    let got = md("![a](img/p.png)");
    assert_eq!(
        got,
        vec![Block::Image {
            src: "img/p.png".into(),
            resolved: Some(PathBuf::from("/tmp/x/img/p.png")),
            alt: "a".into()
        }]
    );
    let got = md("![a](http://e.com/p.png)");
    assert!(
        matches!(&got[0], Block::Image { resolved: None, .. }),
        "{got:?}"
    );
    let got = md("![a](data:image/png;base64,AAAA)");
    assert!(
        matches!(&got[0], Block::Image { resolved: None, .. }),
        "{got:?}"
    );
}

#[test]
fn link_kept() {
    let got = md("[t](https://e.com)");
    assert_eq!(
        got,
        vec![Block::Paragraph(vec![Inline::Text {
            s: "t".into(),
            bold: false,
            italic: false,
            strike: false,
            code: false,
            link: Some("https://e.com".into())
        }])]
    );
}

#[test]
fn quote_nested_list_rule_and_breaks() {
    let got = md("> q\n\n1. a\n   - b\n\n---\n\nl1  \nl2");
    assert!(matches!(&got[0], Block::Quote(b) if b == &vec![Block::Paragraph(vec![t("q")])]));
    let Block::List {
        ordered: true,
        start: 1,
        items,
    } = &got[1]
    else {
        panic!("{got:?}")
    };
    assert!(matches!(
        items[0].blocks[1],
        Block::List { ordered: false, .. }
    ));
    assert_eq!(got[2], Block::Rule);
    assert_eq!(
        got[3],
        Block::Paragraph(vec![t("l1"), Inline::Break, t("l2")])
    );
}

#[test]
fn image_in_heading_stays_inline() {
    let got = md("# T ![a](b)");
    assert_eq!(
        got,
        vec![Block::Heading {
            level: 1,
            content: vec![
                t("T "),
                Inline::Image {
                    src: "b".into(),
                    resolved: Some(PathBuf::from("/tmp/x/b")),
                    alt: "a".into(),
                    link: None
                }
            ]
        }]
    );
}

#[test]
fn image_in_table_cell_stays_in_cell() {
    let got = md("|h|\n|-|\n|x ![a](b.png)|");
    assert_eq!(got.len(), 1, "{got:?}");
    let Block::Table { rows, .. } = &got[0] else {
        panic!("{got:?}")
    };
    assert_eq!(
        rows[0][0],
        vec![
            t("x "),
            Inline::Image {
                src: "b.png".into(),
                resolved: Some(PathBuf::from("/tmp/x/b.png")),
                alt: "a".into(),
                link: None
            }
        ]
    );
}

#[test]
fn linked_image_keeps_link() {
    let got = md("[![b](i.png)](https://u)");
    assert_eq!(
        got,
        vec![Block::Paragraph(vec![Inline::Image {
            src: "i.png".into(),
            resolved: Some(PathBuf::from("/tmp/x/i.png")),
            alt: "b".into(),
            link: Some("https://u".into())
        }])]
    );
}

/// Container nesting depth of a block list, computed without recursion.
fn max_depth(blocks: &[Block]) -> usize {
    let mut stack: Vec<(&[Block], usize)> = vec![(blocks, 0)];
    let mut max = 0;
    while let Some((bs, d)) = stack.pop() {
        max = max.max(d);
        for b in bs {
            match b {
                Block::Quote(inner) | Block::FootnoteDef { blocks: inner, .. } => {
                    stack.push((inner, d + 1))
                }
                Block::List { items, .. } => {
                    for it in items {
                        stack.push((&it.blocks, d + 2));
                    }
                }
                _ => {}
            }
        }
    }
    max
}

fn contains_text(blocks: &[Block], needle: &str) -> bool {
    let mut stack: Vec<&[Block]> = vec![blocks];
    while let Some(bs) = stack.pop() {
        for b in bs {
            match b {
                Block::Paragraph(v) => {
                    if v.iter()
                        .any(|i| matches!(i, Inline::Text { s, .. } if s.contains(needle)))
                    {
                        return true;
                    }
                }
                Block::Quote(inner) | Block::FootnoteDef { blocks: inner, .. } => {
                    stack.push(inner)
                }
                Block::List { items, .. } => stack.extend(items.iter().map(|i| &i.blocks[..])),
                _ => {}
            }
        }
    }
    false
}

/// Runs `f` on a thread with a 512 KB stack, the size of a GCD worker's.
fn on_small_stack(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(512 << 10)
        .spawn(f)
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn deep_quote_nesting_is_capped() {
    on_small_stack(|| {
        let src = format!("{}deep", ">".repeat(200_000));
        let got = md(&src);
        assert!(max_depth(&got) <= 70, "depth {}", max_depth(&got));
        assert!(contains_text(&got, "deep"));
        drop(got);
    });
}

#[test]
fn deep_list_nesting_is_capped() {
    on_small_stack(|| {
        let src = format!("{}x", "- ".repeat(100_000));
        let got = md(&src);
        assert!(max_depth(&got) <= 70 * 2, "depth {}", max_depth(&got));
        assert!(contains_text(&got, "x"));
        drop(got);
    });
}

#[test]
fn moderate_nesting_is_kept() {
    let got = md("> > > a\n");
    assert_eq!(max_depth(&got), 3);
}
