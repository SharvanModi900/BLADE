//! The layout **data model** — the declarative vocabulary a layout engine consumes.
//!
//! These are plain, validated data types only: they say *how a node wants to be sized and placed*, never
//! compute a position. Algorithms (measure/arrange, flex/grid solving) live in `dvr-layout`; results live
//! there too. Keeping the vocabulary here — in the dependency-free base — is what lets the scene nodes carry
//! a declared [`LayoutStyle`] without the scene depending back on the layout engine (which would form a cycle:
//! layout → scene → core).
//!
//! Every type that carries an `f32` is finite-validated via [`LayoutStyle::validate`] before a mutation
//! commits: NaN, infinity, out-of-range percentages, negative padding/gap, and `min > max` constraints are all
//! rejected at the boundary, so the engine downstream never has to special-case poison values.

use crate::geometry::Size;

/// A size contribution along one axis: a literal, a percentage of the reference box, or content-driven.
///
/// `Auto` defers to the engine — a fixed container's auto child fills, a flex/grid container's auto main-axis
/// is content-based (intrinsic). `Percent` is resolved against the containing block's inner size.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub enum Dimension {
    #[default]
    Auto,
    Pixels(f32),
    Percent(f32),
}

impl Dimension {
    /// A literal pixel length.
    pub const fn px(v: f32) -> Self {
        Dimension::Pixels(v)
    }
    /// A percentage of the reference size (0..=100).
    pub const fn pct(v: f32) -> Self {
        Dimension::Percent(v)
    }

    /// Resolve against `reference`, returning `None` for `Auto` (the caller must fall back to content).
    pub fn resolve(self, reference: f32) -> Option<f32> {
        match self {
            Dimension::Auto => None,
            Dimension::Pixels(v) => Some(v),
            Dimension::Percent(p) => Some(reference * p / 100.0),
        }
    }

    fn validate(self) -> Result<(), String> {
        match self {
            Dimension::Auto => Ok(()),
            Dimension::Pixels(v) => {
                if !v.is_finite() {
                    Err("dimension pixels must be finite".into())
                } else if v < 0.0 {
                    Err("dimension pixels must not be negative".into())
                } else {
                    Ok(())
                }
            }
            Dimension::Percent(p) => {
                if !p.is_finite() {
                    Err("dimension percent must be finite".into())
                } else if !(0.0..=100.0).contains(&p) {
                    Err("dimension percent must be in 0..=100".into())
                } else {
                    Ok(())
                }
            }
        }
    }
}

/// A grid track's sizing: content-based, a literal, a percentage, or a fraction of leftover space (`Fr`).
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub enum TrackSize {
    #[default]
    Auto,
    Fixed(f32),
    Percent(f32),
    Fr(f32),
}

impl TrackSize {
    fn validate(self) -> Result<(), String> {
        match self {
            TrackSize::Auto => Ok(()),
            TrackSize::Fixed(v) => {
                if !v.is_finite() || v < 0.0 {
                    Err("grid track fixed size must be finite and non-negative".into())
                } else {
                    Ok(())
                }
            }
            TrackSize::Percent(p) => {
                if !p.is_finite() || !(0.0..=100.0).contains(&p) {
                    Err("grid track percent must be finite and in 0..=100".into())
                } else {
                    Ok(())
                }
            }
            TrackSize::Fr(f) => {
                if !f.is_finite() || f < 0.0 {
                    Err("grid track fr must be finite and non-negative".into())
                } else {
                    Ok(())
                }
            }
        }
    }
}

/// Four directional offsets in logical pixels, reused for margin and padding.
///
/// The struct itself allows any finite value (a negative margin is legal); [`LayoutStyle::validate`] enforces
/// the non-negative rule for padding specifically.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Edges {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl Edges {
    pub const ZERO: Edges = Edges {
        left: 0.0,
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
    };

    pub const fn all(v: f32) -> Self {
        Edges {
            left: v,
            top: v,
            right: v,
            bottom: v,
        }
    }

    pub const fn axes(horizontal: f32, vertical: f32) -> Self {
        Edges {
            left: horizontal,
            right: horizontal,
            top: vertical,
            bottom: vertical,
        }
    }

    pub fn horizontal(self) -> f32 {
        self.left + self.right
    }
    pub fn vertical(self) -> f32 {
        self.top + self.bottom
    }
    /// The content-box size inside this box after subtracting `self` from `outer`.
    pub fn content(self, outer: Size) -> Size {
        Size::new(
            (outer.width - self.horizontal()).max(0.0),
            (outer.height - self.vertical()).max(0.0),
        )
    }
}

/// How a node participates in its parent's layout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Display {
    /// Keeps its authored position; does not arrange children into a flow. The compatibility default.
    #[default]
    Block,
    /// A flex container: children flow along [`LayoutStyle::main_axis`].
    Flex,
    /// A grid container: children placed into [`LayoutStyle::template_cols`] × rows.
    Grid,
    /// Excluded from layout entirely (and, by convention, from paint).
    None,
}

/// Whether a node sits in flow or is pulled out and positioned by its insets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PositionMode {
    /// Laid out in the parent's flow (flex item / grid item / block).
    #[default]
    Relative,
    /// Taken out of flow; positioned against the padding box of its nearest positioned ancestor.
    Absolute,
}

/// The primary flow axis of a flex container.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MainAxis {
    /// Children run left→right (or right→left under [`LayoutDirection::Rtl`]).
    #[default]
    Row,
    /// Children run top→bottom.
    Column,
}

/// Writing/flow direction. Milestone 3 honours `Ltr`/`Rtl` for flex row ordering and leaves `Inherit`/`Ttb`
/// treated as the default flow (documented limit).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LayoutDirection {
    #[default]
    Inherit,
    Ltr,
    Rtl,
    Ttb,
}

/// Cross-axis alignment (and, for a lone flex item, the align value it takes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Alignment {
    #[default]
    Start,
    Center,
    End,
    /// Fill the cross axis (subject to min/max). The flex default for stretched items.
    Stretch,
}

/// Main-axis distribution of a flex/grid container's items.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Justification {
    #[default]
    Start,
    Center,
    End,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

/// What happens to content that exceeds a container's box. Milestone 3 records it and clips nothing at the
/// scene level (the snapshot still carries the full subtree); `Hidden`/`Scroll` are honoured by the engine as
/// overflow policy for intrinsic sizing of the opposite axis.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Overflow {
    #[default]
    Visible,
    Hidden,
    Scroll,
}

/// A node's flex sizing coefficients and base size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FlexItem {
    /// Extra free main-axis space this item absorbs (≥ 0).
    pub grow: f32,
    /// Share of negative free space this item gives up when overflowing (≥ 0).
    pub shrink: f32,
    /// The starting main size before grow/shrink (`Auto` = content basis).
    pub basis: Dimension,
}

impl Default for FlexItem {
    fn default() -> Self {
        FlexItem {
            grow: 0.0,
            shrink: 1.0,
            basis: Dimension::Auto,
        }
    }
}

/// Where a grid item sits and how many tracks it covers. `None` starts mean "auto-placed".
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridPlacement {
    /// 0-based column line, or `None` to auto-place.
    pub col: Option<u16>,
    /// 0-based row line, or `None` to auto-place.
    pub row: Option<u16>,
    pub col_span: u16,
    pub row_span: u16,
}

impl Default for GridPlacement {
    fn default() -> Self {
        GridPlacement {
            col: None,
            row: None,
            col_span: 1,
            row_span: 1,
        }
    }
}

/// Everything a node declares about its own layout. One `LayoutStyle` per node; the engine turns the tree of
/// these plus a viewport into computed geometry (the algorithms live in the separate `dvr-layout` crate).
///
/// Declared intent stays separate from computed result: a node never reads back its solved frame from here —
/// the engine writes resolved position/size into the node's visual state on commit.
#[derive(Clone, Debug, PartialEq)]
pub struct LayoutStyle {
    pub display: Display,
    pub position: PositionMode,
    pub direction: LayoutDirection,
    /// Flex primary axis (ignored unless `display == Flex`).
    pub main_axis: MainAxis,
    pub width: Dimension,
    pub height: Dimension,
    pub min_width: Option<f32>,
    pub max_width: Option<f32>,
    pub min_height: Option<f32>,
    pub max_height: Option<f32>,
    pub margin: Edges,
    pub padding: Edges,
    /// Single inter-item gap for flex.
    pub gap: f32,
    /// Independent grid gaps.
    pub row_gap: f32,
    pub column_gap: f32,
    pub justify: Justification,
    pub align: Alignment,
    pub align_self: Option<Alignment>,
    pub overflow: Overflow,
    pub flex: FlexItem,
    /// Absolute-position insets (used when `position == Absolute`).
    pub inset_left: Option<f32>,
    pub inset_top: Option<f32>,
    pub inset_right: Option<f32>,
    pub inset_bottom: Option<f32>,
    /// Grid track definitions (`display == Grid`); the engine creates implicit `Auto` tracks when empty.
    pub template_cols: Vec<TrackSize>,
    pub template_rows: Vec<TrackSize>,
    pub placement: GridPlacement,
}

impl Default for LayoutStyle {
    fn default() -> Self {
        LayoutStyle {
            display: Display::Block,
            position: PositionMode::Relative,
            direction: LayoutDirection::Inherit,
            main_axis: MainAxis::Row,
            width: Dimension::Auto,
            height: Dimension::Auto,
            min_width: None,
            max_width: None,
            min_height: None,
            max_height: None,
            margin: Edges::ZERO,
            padding: Edges::ZERO,
            gap: 0.0,
            row_gap: 0.0,
            column_gap: 0.0,
            justify: Justification::Start,
            align: Alignment::Stretch,
            align_self: None,
            overflow: Overflow::Visible,
            flex: FlexItem::default(),
            inset_left: None,
            inset_top: None,
            inset_right: None,
            inset_bottom: None,
            template_cols: Vec::new(),
            template_rows: Vec::new(),
            placement: GridPlacement::default(),
        }
    }
}

impl LayoutStyle {
    /// A flex container along `axis`.
    pub fn flex(axis: MainAxis) -> Self {
        LayoutStyle {
            display: Display::Flex,
            main_axis: axis,
            ..LayoutStyle::default()
        }
    }
    /// A flex row container.
    pub fn row() -> Self {
        Self::flex(MainAxis::Row)
    }
    /// A flex column container.
    pub fn column() -> Self {
        Self::flex(MainAxis::Column)
    }
    /// A grid container.
    pub fn grid() -> Self {
        LayoutStyle {
            display: Display::Grid,
            ..LayoutStyle::default()
        }
    }
    /// An absolutely positioned node taken out of flow.
    pub fn absolute() -> Self {
        LayoutStyle {
            position: PositionMode::Absolute,
            ..LayoutStyle::default()
        }
    }

    /// Reject values the engine could not honour: non-finite anywhere, out-of-range percentages, negative
    /// padding/gap, `min > max`, negative flex coefficients, and zero/absurd grid spans.
    pub fn validate(&self) -> Result<(), String> {
        // Named finite-check helper keeps the wall of field checks readable.
        let finite = |name: &str, v: f32| -> Result<(), String> {
            if v.is_finite() {
                Ok(())
            } else {
                Err(format!("{name} must be finite"))
            }
        };
        let nonneg = |name: &str, v: f32| -> Result<(), String> {
            if !v.is_finite() {
                Err(format!("{name} must be finite"))
            } else if v < 0.0 {
                Err(format!("{name} must not be negative"))
            } else {
                Ok(())
            }
        };

        self.width.validate()?;
        self.height.validate()?;
        self.flex.basis.validate()?;

        for (name, e) in [("margin", &self.margin), ("padding", &self.padding)] {
            finite(&format!("{name}.left"), e.left)?;
            finite(&format!("{name}.top"), e.top)?;
            finite(&format!("{name}.right"), e.right)?;
            finite(&format!("{name}.bottom"), e.bottom)?;
        }
        // Padding is an interior box inset: negative padding has no layout meaning.
        for (name, v) in [
            ("padding.left", self.padding.left),
            ("padding.top", self.padding.top),
            ("padding.right", self.padding.right),
            ("padding.bottom", self.padding.bottom),
        ] {
            nonneg(name, v)?;
        }
        nonneg("gap", self.gap)?;
        nonneg("row_gap", self.row_gap)?;
        nonneg("column_gap", self.column_gap)?;

        for (name, v) in [
            ("min_width", self.min_width),
            ("max_width", self.max_width),
            ("min_height", self.min_height),
            ("max_height", self.max_height),
            ("inset_left", self.inset_left),
            ("inset_top", self.inset_top),
            ("inset_right", self.inset_right),
            ("inset_bottom", self.inset_bottom),
        ] {
            if let Some(v) = v {
                finite(name, v)?;
            }
        }
        // A lower bound above its upper bound is a contradiction the engine cannot satisfy.
        if let (Some(min), Some(max)) = (self.min_width, self.max_width) {
            if min > max {
                return Err("min_width exceeds max_width".into());
            }
        }
        if let (Some(min), Some(max)) = (self.min_height, self.max_height) {
            if min > max {
                return Err("min_height exceeds max_height".into());
            }
        }

        nonneg("flex.grow", self.flex.grow)?;
        nonneg("flex.shrink", self.flex.shrink)?;

        for t in self.template_cols.iter().chain(self.template_rows.iter()) {
            t.validate()?;
        }
        if self.placement.col_span == 0 || self.placement.row_span == 0 {
            return Err("grid span must be at least 1".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dimension_resolve() {
        assert_eq!(Dimension::Auto.resolve(500.0), None);
        assert_eq!(Dimension::px(120.0).resolve(500.0), Some(120.0));
        assert_eq!(Dimension::pct(50.0).resolve(400.0), Some(200.0));
    }

    #[test]
    fn edges_helpers() {
        let e = Edges::axes(10.0, 20.0);
        assert_eq!(e.horizontal(), 20.0);
        assert_eq!(e.vertical(), 40.0);
        assert_eq!(e.content(Size::new(100.0, 100.0)), Size::new(80.0, 60.0));
        // Never negative, even when padding exceeds the box.
        assert_eq!(
            Edges::all(60.0).content(Size::new(100.0, 50.0)),
            Size::new(0.0, 0.0)
        );
    }

    #[test]
    fn default_style_is_block_and_valid() {
        let s = LayoutStyle::default();
        assert_eq!(s.display, Display::Block);
        assert_eq!(s.width, Dimension::Auto);
        assert!(s.validate().is_ok());
    }

    #[test]
    fn validate_rejects_non_finite() {
        let nan_w = LayoutStyle {
            width: Dimension::px(f32::NAN),
            ..Default::default()
        };
        assert!(nan_w.validate().is_err());
        let inf_pad = LayoutStyle {
            padding: Edges {
                left: f32::INFINITY,
                ..Edges::ZERO
            },
            ..Default::default()
        };
        assert!(inf_pad.validate().is_err());
        let nan_gap = LayoutStyle {
            gap: f32::NAN,
            ..Default::default()
        };
        assert!(nan_gap.validate().is_err());
    }

    #[test]
    fn validate_rejects_bad_percent_and_negative_dimension() {
        assert!(Dimension::pct(120.0).validate().is_err());
        assert!(Dimension::pct(-1.0).validate().is_err());
        assert!(Dimension::px(-5.0).validate().is_err());
    }

    #[test]
    fn validate_rejects_negative_padding_and_gap_but_allows_negative_margin() {
        let mut s = LayoutStyle::row();
        s.margin.left = -8.0; // legal
        assert!(s.validate().is_ok());
        s.padding.top = -1.0; // illegal
        assert!(s.validate().is_err());
        s.padding.top = 0.0;
        s.column_gap = -2.0; // illegal
        assert!(s.validate().is_err());
    }

    #[test]
    fn validate_rejects_min_above_max() {
        let bad = LayoutStyle {
            min_width: Some(200.0),
            max_width: Some(100.0),
            ..Default::default()
        };
        assert!(bad.validate().is_err());
        let ok = LayoutStyle {
            min_width: Some(200.0),
            max_width: Some(300.0),
            ..Default::default()
        };
        assert!(ok.validate().is_ok());
    }

    #[test]
    fn validate_rejects_negative_flex_and_bad_grid() {
        let mut s = LayoutStyle::row();
        s.flex.grow = -1.0;
        assert!(s.validate().is_err());
        s.flex.grow = 1.0;
        let mut g = LayoutStyle::grid();
        g.template_cols = vec![TrackSize::Fr(-2.0)];
        assert!(g.validate().is_err());
        g.template_cols = vec![TrackSize::Fr(2.0)];
        g.placement.col_span = 0;
        assert!(g.validate().is_err());
    }

    #[test]
    fn constructors_set_the_expected_display() {
        assert_eq!(LayoutStyle::row().display, Display::Flex);
        assert_eq!(LayoutStyle::row().main_axis, MainAxis::Row);
        assert_eq!(LayoutStyle::column().main_axis, MainAxis::Column);
        assert_eq!(LayoutStyle::grid().display, Display::Grid);
        assert_eq!(LayoutStyle::absolute().position, PositionMode::Absolute);
    }
}
