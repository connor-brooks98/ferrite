//! A compact, read-only element tree of one XML part (or of one block of a large part), for the
//! paged Office readers, which look things up the way the OOXML inheritance rules are written
//! ("the `a:lvl2pPr` of the layout placeholder's `a:lstStyle`").
//!
//! Nodes are stored in document order, so an element's descendants are the nodes right after it
//! up to its `end`: every traversal is a loop over indices, never recursion. Elements nested
//! deeper than `MAX_DEPTH` are dropped with their subtrees, and a tree refuses to grow past its
//! node cap (`Error::TooLarge`), checked before each node is added.

use super::{Ev, Rd, attr_value, walk};
use crate::Error;
use quick_xml::events::BytesStart;

/// Deepest element kept (the root is depth 0).
const MAX_DEPTH: usize = 256;

#[derive(Debug, Clone, Copy, Default)]
struct Span {
    start: u32,
    len: u32,
}

#[derive(Debug, Clone, Copy)]
struct Node {
    name: Span,
    /// Range in `attrs`.
    attrs: (u32, u32),
    text: Span,
    /// One past the last descendant.
    end: u32,
}

#[derive(Debug, Clone, Copy)]
struct Attr {
    /// Local name (no prefix).
    key: Span,
    prefixed: bool,
    val: Span,
}

#[derive(Debug, Default)]
pub(crate) struct Dom {
    nodes: Vec<Node>,
    attrs: Vec<Attr>,
    buf: String,
}

impl Dom {
    /// The whole of `xml`, at most `max_nodes` elements.
    pub(crate) fn parse(xml: &[u8], rd: &mut Rd, max_nodes: usize) -> Result<Dom, Error> {
        let mut b = Builder::new(max_nodes);
        let mut err = None;
        walk(xml, rd, |ev| match b.event(&ev) {
            Ok(()) => true,
            Err(e) => {
                err = Some(e);
                false
            }
        })?;
        match err {
            Some(e) => Err(e),
            None => Ok(b.dom),
        }
    }

    pub(crate) fn root(&self) -> Option<El<'_>> {
        (!self.nodes.is_empty()).then_some(El { dom: self, i: 0 })
    }

    pub(crate) fn len(&self) -> usize {
        self.nodes.len()
    }

    fn str(&self, s: Span) -> &str {
        // (Non-panicking accessors here and below keep panic locations, which are relocated
        // constants, out of the binary.)
        self.buf
            .get(s.start as usize..(s.start + s.len) as usize)
            .unwrap_or("")
    }

    fn push(&mut self, s: &str) -> Span {
        let start = self.buf.len() as u32;
        self.buf.push_str(s);
        Span {
            start,
            len: s.len() as u32,
        }
    }
}

/// Builds a `Dom` from walker events.
pub(crate) struct Builder {
    dom: Dom,
    stack: Vec<u32>,
    /// Depth inside a dropped (too deep) subtree.
    skip: usize,
    max_nodes: usize,
}

impl Builder {
    pub(crate) fn new(max_nodes: usize) -> Builder {
        Builder {
            dom: Dom::default(),
            stack: Vec::new(),
            skip: 0,
            max_nodes,
        }
    }

    /// Whether the root element has been closed.
    pub(crate) fn done(&self) -> bool {
        self.stack.is_empty() && self.skip == 0 && !self.dom.nodes.is_empty()
    }

    pub(crate) fn finish(self) -> Dom {
        self.dom
    }

    pub(crate) fn event(&mut self, ev: &Ev) -> Result<(), Error> {
        match ev {
            Ev::Start(e) => self.start(e),
            Ev::End(_) => {
                if self.skip > 0 {
                    self.skip -= 1;
                } else if let Some(i) = self.stack.pop() {
                    let end = self.dom.nodes.len() as u32;
                    if let Some(n) = self.dom.nodes.get_mut(i as usize) {
                        n.end = end;
                    }
                }
                Ok(())
            }
            Ev::Text(t) => {
                if self.skip > 0 {
                    return Ok(());
                }
                if let Some(&i) = self.stack.last() {
                    let at = self.dom.buf.len() as u32;
                    let Some(n) = self.dom.nodes.get(i as usize).map(|n| n.text) else {
                        return Ok(());
                    };
                    // Text split by entity references arrives in pieces; keep it only while it
                    // stays contiguous (mixed content between children is not needed).
                    if n.len == 0 || n.start + n.len == at {
                        let s = self.dom.push(t);
                        if let Some(node) = self.dom.nodes.get_mut(i as usize) {
                            if node.text.len == 0 {
                                node.text = s;
                            } else {
                                node.text.len += s.len;
                            }
                        }
                    }
                }
                Ok(())
            }
        }
    }

    fn start(&mut self, e: &BytesStart) -> Result<(), Error> {
        if self.skip > 0 || self.stack.len() >= MAX_DEPTH {
            self.skip += 1;
            return Ok(());
        }
        if self.dom.nodes.len() >= self.max_nodes || self.dom.nodes.len() >= u32::MAX as usize {
            return Err(Error::TooLarge);
        }
        let name = self
            .dom
            .push(e.local_name().as_ref());
        let first = self.dom.attrs.len() as u32;
        for a in e.attributes().flatten() {
            let key = a.key;
            let prefix = key.prefix();
            if prefix.is_some_and(|p| p.as_ref() == "xmlns") || key.as_ref() == "xmlns" {
                continue;
            }
            let k = self
                .dom
                .push(key.local_name().as_ref());
            let v = self.dom.push(&attr_value(&a));
            self.dom.attrs.push(Attr {
                key: k,
                prefixed: prefix.is_some(),
                val: v,
            });
        }
        let i = self.dom.nodes.len() as u32;
        self.dom.nodes.push(Node {
            name,
            attrs: (first, self.dom.attrs.len() as u32),
            text: Span::default(),
            end: i + 1,
        });
        self.stack.push(i);
        Ok(())
    }
}

/// Walk `xml` and hand each element at `depth` (the root is 0) to `f` as a tree of its own,
/// each at most `max_nodes` elements. `f` returns false to stop. Elements above `depth` are only
/// counted against the budget.
pub(crate) fn each_at_depth(
    xml: &[u8],
    rd: &mut Rd,
    depth: usize,
    max_nodes: usize,
    mut f: impl FnMut(Dom) -> Result<bool, Error>,
) -> Result<(), Error> {
    let mut level = 0usize;
    let mut cur: Option<Builder> = None;
    let mut err = None;
    walk(xml, rd, |ev| {
        let r = (|| -> Result<bool, Error> {
            if let Some(b) = cur.as_mut() {
                b.event(&ev)?;
                if b.done() {
                    let dom = cur.take().map(Builder::finish).unwrap_or_default();
                    level -= 1;
                    return f(dom);
                }
                return Ok(true);
            }
            match ev {
                Ev::Start(_) => {
                    if level == depth {
                        let mut b = Builder::new(max_nodes);
                        b.event(&ev)?;
                        cur = Some(b);
                    }
                    level += 1;
                }
                Ev::End(_) => level = level.saturating_sub(1),
                Ev::Text(_) => {}
            }
            Ok(true)
        })();
        match r {
            Ok(go) => go,
            Err(e) => {
                err = Some(e);
                false
            }
        }
    })?;
    match err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// One element of a `Dom`.
#[derive(Clone, Copy)]
pub(crate) struct El<'a> {
    dom: &'a Dom,
    i: u32,
}

impl<'a> El<'a> {
    fn node(&self) -> &'a Node {
        static NONE: Node = Node {
            name: Span { start: 0, len: 0 },
            attrs: (0, 0),
            text: Span { start: 0, len: 0 },
            end: 0,
        };
        self.dom.nodes.get(self.i as usize).unwrap_or(&NONE)
    }

    #[inline(never)]
    pub(crate) fn name(&self) -> &'a str {
        self.dom.str(self.node().name)
    }

    #[inline(never)]
    pub(crate) fn is(&self, name: &str) -> bool {
        self.name() == name
    }

    /// The first attribute with this local name.
    #[inline(never)]
    pub(crate) fn attr(&self, local: &str) -> Option<&'a str> {
        let (a, b) = self.node().attrs;
        self.dom
            .attrs
            .get(a as usize..b as usize)
            .unwrap_or(&[])
            .iter()
            .find(|at| self.dom.str(at.key) == local)
            .map(|at| self.dom.str(at.val))
    }

    /// A prefixed attribute (`r:id`, `r:embed`), not a plain one of the same local name.
    #[inline(never)]
    pub(crate) fn rid(&self, local: &str) -> Option<&'a str> {
        let (a, b) = self.node().attrs;
        self.dom
            .attrs
            .get(a as usize..b as usize)
            .unwrap_or(&[])
            .iter()
            .find(|at| at.prefixed && self.dom.str(at.key) == local)
            .map(|at| self.dom.str(at.val))
    }

    #[inline(never)]
    pub(crate) fn text(&self) -> &'a str {
        self.dom.str(self.node().text)
    }

    /// Direct children.
    pub(crate) fn kids(&self) -> Kids<'a> {
        Kids {
            dom: self.dom,
            next: self.i + 1,
            end: self.node().end,
        }
    }

    #[inline(never)]
    pub(crate) fn kid(&self, name: &str) -> Option<El<'a>> {
        self.kids().find(|k| k.is(name))
    }

    /// The child at the end of a `/`-separated path of names ("cSld/spTree"). A string, not a
    /// slice of names: slices of `&str` are relocated constants, strings are not.
    #[inline(never)]
    pub(crate) fn path(&self, names: &str) -> Option<El<'a>> {
        let mut e = *self;
        for n in names.split('/') {
            e = e.kid(n)?;
        }
        Some(e)
    }

    /// Every descendant in document order (not `self`).
    pub(crate) fn descendants(&self) -> impl Iterator<Item = El<'a>> + use<'a> {
        let dom = self.dom;
        (self.i + 1..self.node().end).map(move |i| El { dom, i })
    }

    /// The first descendant with this name.
    #[inline(never)]
    pub(crate) fn find(&self, name: &str) -> Option<El<'a>> {
        self.descendants().find(|d| d.is(name))
    }

    /// Index of the first node after this element's subtree (to skip it in `descendants`).
    pub(crate) fn end(&self) -> u32 {
        self.node().end
    }

    pub(crate) fn index(&self) -> u32 {
        self.i
    }

    /// The element at `index` of the same tree.
    pub(crate) fn at(&self, index: u32) -> El<'a> {
        El {
            dom: self.dom,
            i: index,
        }
    }

    /// An attribute as a number (`None` when absent or not a finite number).
    #[inline(never)]
    pub(crate) fn num(&self, local: &str) -> Option<f64> {
        self.attr(local)
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite())
    }

    /// An on/off property: present and not "0"/"false"/"off".
    #[inline(never)]
    pub(crate) fn on(&self) -> bool {
        !matches!(self.attr("val"), Some("0" | "false" | "off"))
    }
}

/// Direct children of an element.
#[derive(Clone, Copy)]
pub(crate) struct Kids<'a> {
    dom: &'a Dom,
    next: u32,
    end: u32,
}

impl<'a> Iterator for Kids<'a> {
    type Item = El<'a>;
    fn next(&mut self) -> Option<El<'a>> {
        if self.next >= self.end {
            return None;
        }
        let e = El {
            dom: self.dom,
            i: self.next,
        };
        self.next = e.node().end;
        Some(e)
    }
}
