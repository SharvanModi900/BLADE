//! A view as the runtime sees it: declared elements, in declared order, addressed by identity.
//!
//! # Why the tree is keyed by symbol and not by position
//!
//! [`ElementWire`](crate::definition::surface::ElementWire)'s `name` field exists so that a view can gain a node
//! without moving anything else's derived state — focus, scroll, which row the caller is standing on. A list
//! index cannot keep that promise: inserting a heading above a status moves the status, and the state that
//! belonged to it silently lands on whatever slid into slot zero. So a [`Site`] names an *element identity*, which
//! [`crate::identity`] makes stable across a rename-free edit, and a position is only ever a rendering detail
//! obtained from it.
//!
//! # What is *not* here
//!
//! No children, no nesting, no layout hints. A [`ViewIr`] declares a flat list of
//! elements, and an engine that invented a hierarchy to render would be designing the surface format from the
//! renderer instead of from the application. Nor is anything durable: a tree is rebuilt from the definition on
//! every frame, which is what [`Region::Experience`](crate::memory::Region::Experience) being `Rebuilt` already
//! promised.

use crate::definition::ir::{ApplicationIr, ElementIr, ElementKind, ViewIr, ViewKind};
use crate::identity::{ObjId, SymbolId};

/// One node: what the declaration says, in the form a frame can lay out.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Node {
    pub element: SymbolId,
    pub kind: ElementKind,
    /// The declared label, or the last part of the element's identity path when it declared none.
    pub label: String,
    /// Whether the element binds anything. A heading does not, and so answers a label rather than a value.
    pub binds: bool,
    pub writable: bool,
    /// The unit whose rows this element presents, or `None` for a heading and a button.
    pub unit: Option<SymbolId>,
}

impl Node {
    /// The label as declared, falling back to the identity path's tail — the same name a dump prints, so that a
    /// reader can match an unlabelled column to the element that produced it. One rule, on the declaration:
    /// see [`ElementIr::display`].
    fn label(ir: &ApplicationIr, element: &ElementIr) -> String {
        element.display(ir.symbol_path(element.id))
    }

    /// Whether a frame may draw this node's value out of a row.
    pub fn presents(&self) -> bool {
        self.unit.is_some() && self.binds
    }

    /// Whether an operation is what this node stands for.
    pub fn invokes(&self) -> bool {
        self.kind == ElementKind::Button
    }
}

/// Where a view's derived presentation state stands: by identity, never by slot.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Site {
    pub element: SymbolId,
    pub row: Option<ObjId>,
}

/// A view's declared elements, ready to lay out.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Tree {
    pub view: SymbolId,
    pub name: String,
    pub kind: ViewKind,
    pub unit: SymbolId,
    nodes: Vec<Node>,
}

impl Tree {
    /// The tree a view declares. `None` says the definition never declared that view, which the caller reports
    /// rather than drawing an empty frame and calling it the application's answer.
    pub fn build(ir: &ApplicationIr, view: SymbolId) -> Option<Tree> {
        let view: &ViewIr = ir.view(view)?;
        Some(Tree {
            view: view.id,
            name: view.name.to_string(),
            kind: view.kind,
            unit: view.unit,
            nodes: view
                .elements
                .iter()
                .map(|element| Node {
                    element: element.id,
                    kind: element.kind,
                    label: Node::label(ir, element),
                    binds: element.bind.is_some(),
                    writable: element.writable,
                    // One rule for every engine that asks: see `ApplicationIr::element_unit`.
                    unit: ir.element_unit(element.id),
                })
                .collect(),
        })
    }

    /// The nodes in the order the definition declared them, which is the order a frame renders and the order a
    /// plan's repaints arrive in.
    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    pub fn node(&self, element: SymbolId) -> Option<&Node> {
        self.nodes.iter().find(|node| node.element == element)
    }

    /// Where a node sits in the declared order. Kept because a table has to draw columns in it — and because a
    /// [`Site`] must not be built from it.
    pub fn position(&self, element: SymbolId) -> Option<usize> {
        self.nodes.iter().position(|node| node.element == element)
    }

    /// The site of one element of this view, at one of its rows. `None` for an element the view does not
    /// declare, which is the whole difference between naming and pointing: an index into a *different* tree
    /// would still succeed and quietly mean something else.
    pub fn site(&self, element: SymbolId, row: Option<ObjId>) -> Option<Site> {
        self.node(element).map(|_| Site { element, row })
    }

    /// The nodes a repaint can answer, in declared order.
    pub fn bound(&self) -> Vec<&Node> {
        self.nodes.iter().filter(|node| node.binds).collect()
    }

    /// The nodes whose value the caller may change, which a frame marks rather than hides.
    pub fn editable(&self) -> Vec<&Node> {
        self.nodes.iter().filter(|node| node.writable).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostic::Diagnostics;

    /// The same view, with and without a node declared above the one the caller is standing on. Everything the
    /// test below asserts follows from having only these two documents.
    fn board(insert: bool) -> Tree {
        let filler = if insert {
            r#"{"kind":"heading","name":"notice","label":"New notice"},"#
        } else {
            ""
        };
        let source = format!(
            r#"{{"format":"uar/1","app":{{"name":"shop","version":"0.1.0"}},
            "units":[{{"name":"widget","properties":[
                {{"name":"count","type":"int","required":true}},
                {{"name":"shown","type":"int","derived":"1"}}]}}],
            "views":[{{"name":"board","unit":"widget","kind":"list","elements":[
                {filler}
                {{"kind":"status","name":"shown","bind":"shown"}},
                {{"kind":"button","name":"push","label":"Push"}}]}}]}}"#
        );
        let mut lowered = Diagnostics::new();
        let ir = crate::compiler::lower::build(&source, &mut lowered).expect("fixture lowers");
        Tree::build(&ir, ir.view_by_name("board").expect("board").id)
            .expect("a declared view builds a tree")
    }

    /// The node a caller would be standing on: the first one the view declares.
    fn first(tree: &Tree) -> &Node {
        tree.nodes().first().expect("the view declares elements")
    }

    #[test]
    fn a_tree_keeps_the_declared_order_and_labels() {
        let tree = board(true);
        let kinds: Vec<ElementKind> = tree.nodes().iter().map(|node| node.kind).collect();
        assert_eq!(
            kinds,
            vec![
                ElementKind::Heading,
                ElementKind::Status,
                ElementKind::Button
            ],
            "the frame is the declaration, in order"
        );
        assert_eq!(
            tree.nodes()[0].label,
            "New notice",
            "a declared label is used as written"
        );
        let presents: Vec<&str> = tree
            .nodes()
            .iter()
            .filter(|node| node.presents())
            .map(|node| node.label.as_str())
            .collect();
        assert_eq!(
            presents,
            vec!["shown"],
            "a heading carries no rows and a button invokes an operation, so neither is a column"
        );
    }

    #[test]
    fn an_element_keeps_its_site_when_a_node_is_inserted_above_it() {
        // The promise the surface format makes about why an element needs a name at all.
        let plain = board(false);
        let grown = board(true);
        let row = ObjId::new(plain.unit, 7);

        // `shown` is first in one document and second in the other.
        let before = first(&plain);
        let after = &grown.nodes()[1];
        assert_eq!(before.element, after.element, "one element, one identity");
        assert_eq!(plain.position(before.element), Some(0));
        assert_eq!(grown.position(after.element), Some(1), "and its slot moved");
        assert_eq!(
            plain.site(before.element, Some(row)),
            grown.site(after.element, Some(row)),
            "the site that survives the edit names the element, not the position"
        );
        assert_eq!(
            plain.site(before.element, None),
            grown.site(after.element, None),
            "including a view with no row selected yet"
        );
    }

    #[test]
    fn a_site_only_names_an_element_this_view_declares() {
        let plain = board(false);
        let grown = board(true);
        let foreign = grown.nodes()[0].element;
        assert!(
            !plain.nodes().iter().any(|node| node.element == foreign),
            "the inserted heading is absent from the older tree"
        );
        assert_eq!(
            plain.site(foreign, None),
            None,
            "and pointing at it is refused rather than aimed at slot zero"
        );
    }
}
