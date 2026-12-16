//! The candidate panel is drawn on the CPU into one bitmap that becomes its
//! layer's contents (Core Animation's GPU drawing cost about 70 MB). This is
//! the pure part: the bitmap's pixel size, capped, and the single slot that
//! keeps at most one bitmap and drops the old one before making a new one.

//! Backing store sizing and single-slot reuse for CPU-rendered UI content.

/// Maximum backing dimension in pixels for either axis.
pub(crate) const MAX_BACKING_DIM: usize = 4096;
/// Maximum total backing pixel count (8,388,608 px, about 32 MiB).
pub(crate) const MAX_BACKING_PIXELS: usize = 4096 * 2048;

/// Computed backing-store geometry for a UI panel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct BackingSpec {
    pub(crate) pixel_width: usize,
    pub(crate) pixel_height: usize,
    pub(crate) scale_x: f64,
    pub(crate) scale_y: f64,
    pub(crate) contents_scale: f64,
}

/// Decision for whether an existing backing buffer can be reused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BackingAction {
    Reuse,
    Allocate { width: usize, height: usize },
}

/// Holds at most one backing buffer along with its pixel dimensions.
pub(crate) struct BackingSlot<T> {
    entry: Option<((usize, usize), T)>,
}

impl BackingSpec {
    /// Computes a backing-store specification for logical bounds in points.
    pub(crate) fn for_bounds(width_pt: f64, height_pt: f64, backing_scale: f64) -> Option<Self> {
        if !width_pt.is_finite()
            || !height_pt.is_finite()
            || width_pt <= 0.0
            || height_pt <= 0.0
            || width_pt <= f64::MIN_POSITIVE
            || height_pt <= f64::MIN_POSITIVE
        {
            return None;
        }

        let base_scale = if backing_scale.is_finite() && backing_scale > 0.0 {
            backing_scale
        } else {
            1.0
        };

        let max_dim = MAX_BACKING_DIM as f64;
        let dim_scale = (max_dim / width_pt)
            .min(max_dim / height_pt)
            .min(base_scale);

        let w_after = width_pt * dim_scale;
        let h_after = height_pt * dim_scale;
        let area = w_after * h_after;
        let effective_scale = if area > MAX_BACKING_PIXELS as f64 {
            dim_scale * ((MAX_BACKING_PIXELS as f64) / area).sqrt()
        } else {
            dim_scale
        };

        if !effective_scale.is_finite() || effective_scale <= 0.0 {
            return None;
        }

        let mut pw = (width_pt * effective_scale).ceil().clamp(1.0, max_dim) as usize;
        let mut ph = (height_pt * effective_scale).ceil().clamp(1.0, max_dim) as usize;
        if pw.saturating_mul(ph) > MAX_BACKING_PIXELS {
            if pw >= ph {
                pw = (MAX_BACKING_PIXELS / ph).max(1);
            } else {
                ph = (MAX_BACKING_PIXELS / pw).max(1);
            }
        }

        let scale_x = pw as f64 / width_pt;
        let scale_y = ph as f64 / height_pt;
        if !scale_x.is_finite() || scale_x <= 0.0 || !scale_y.is_finite() || scale_y <= 0.0 {
            return None;
        }

        let capped = effective_scale < base_scale
            || (pw as f64) < (width_pt * base_scale)
            || (ph as f64) < (height_pt * base_scale);
        let contents_scale = if capped {
            scale_x.min(scale_y)
        } else {
            base_scale
        };
        if !contents_scale.is_finite() || contents_scale <= 0.0 {
            return None;
        }

        Some(Self {
            pixel_width: pw,
            pixel_height: ph,
            scale_x,
            scale_y,
            contents_scale,
        })
    }
}

/// Decides whether the current backing size can satisfy the target spec.
pub(crate) fn backing_action(
    current: Option<(usize, usize)>,
    target: BackingSpec,
) -> BackingAction {
    if current == Some((target.pixel_width, target.pixel_height)) {
        BackingAction::Reuse
    } else {
        BackingAction::Allocate {
            width: target.pixel_width,
            height: target.pixel_height,
        }
    }
}

impl<T> BackingSlot<T> {
    pub(crate) const fn new() -> Self {
        Self { entry: None }
    }

    pub(crate) fn dimensions(&self) -> Option<(usize, usize)> {
        self.entry.as_ref().map(|(dimensions, _)| *dimensions)
    }

    /// The kept value, if any.
    pub(crate) fn get(&self) -> Option<&T> {
        self.entry.as_ref().map(|(_, value)| value)
    }

    pub(crate) fn clear(&mut self) {
        self.entry = None;
    }

    pub(crate) fn get_or_create(
        &mut self,
        spec: BackingSpec,
        create: impl FnOnce(usize, usize) -> Option<T>,
    ) -> Option<&T> {
        match backing_action(self.dimensions(), spec) {
            BackingAction::Reuse => self.entry.as_ref().map(|(_, value)| value),
            BackingAction::Allocate { width, height } => {
                self.entry = None;
                let value = create(width, height)?;
                self.entry = Some(((width, height), value));
                self.entry.as_ref().map(|(_, value)| value)
            }
        }
    }
}

impl<T> Default for BackingSlot<T> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    fn spec(width: f64, height: f64, scale: f64) -> BackingSpec {
        BackingSpec::for_bounds(width, height, scale).expect("valid backing spec")
    }

    #[test]
    fn normal_integer_bounds_are_exact() {
        for (width, height) in [(260.0, 328.0), (320.0, 200.0), (180.0, 96.0)] {
            for scale in [1.0, 2.0, 3.0] {
                let computed = spec(width, height, scale);
                assert_eq!(computed.pixel_width, (width * scale) as usize);
                assert_eq!(computed.pixel_height, (height * scale) as usize);
                assert_eq!(computed.scale_x, scale);
                assert_eq!(computed.scale_y, scale);
                assert_eq!(computed.contents_scale, scale);
            }
        }

        let list = spec(260.0, 328.0, 2.0);
        assert_eq!(list.pixel_width, 520);
        assert_eq!(list.pixel_height, 656);
        assert_eq!(list.scale_x, 2.0);
        assert_eq!(list.scale_y, 2.0);
        assert_eq!(list.contents_scale, 2.0);
    }

    #[test]
    fn fractional_points_round_up_and_preserve_scale_relation() {
        for scale in [1.0, 2.0] {
            let computed = spec(250.5, 328.0, scale);
            assert_eq!(computed.pixel_width, (250.5_f64 * scale).ceil() as usize);
            assert_eq!(computed.pixel_height, 328_usize * scale as usize);
            assert_eq!(computed.scale_x * 250.5, computed.pixel_width as f64);
            assert_eq!(computed.scale_y * 328.0, computed.pixel_height as f64);
        }
    }

    #[test]
    fn invalid_bounds_return_none_without_panicking() {
        let invalid = [
            (0.0, 100.0),
            (100.0, 0.0),
            (-1.0, 100.0),
            (100.0, -1.0),
            (f64::NAN, 100.0),
            (100.0, f64::NAN),
            (f64::INFINITY, 100.0),
            (100.0, f64::INFINITY),
            (f64::NEG_INFINITY, 100.0),
            (100.0, f64::NEG_INFINITY),
            (f64::MIN_POSITIVE, 100.0),
            (100.0, f64::MIN_POSITIVE),
            (f64::MIN_POSITIVE, f64::MIN_POSITIVE),
        ];
        for (width, height) in invalid {
            assert!(
                BackingSpec::for_bounds(width, height, 1.0).is_none(),
                "expected None for width={width}, height={height}"
            );
        }
    }

    #[test]
    fn invalid_backing_scale_falls_back_to_one() {
        let baseline = spec(260.0, 328.0, 1.0);
        for scale in [0.0, -2.0, f64::NAN, f64::INFINITY] {
            assert_eq!(
                BackingSpec::for_bounds(260.0, 328.0, scale),
                Some(baseline),
                "expected fallback to 1.0 for scale={scale}"
            );
        }
    }

    #[test]
    fn huge_bounds_and_scale_stay_within_limits() {
        let cases = [
            (100_000.0, 100_000.0, 1.0),
            (1e308, 100.0, 1.0),
            (50_000.0, 10.0, 1.0),
            (260.0, 328.0, 1e20),
            (1e308, 1e308, 1.0),
        ];
        for (width, height, scale) in cases {
            let computed = spec(width, height, scale);
            assert!(computed.pixel_width >= 1);
            assert!(computed.pixel_width <= MAX_BACKING_DIM);
            assert!(computed.pixel_height >= 1);
            assert!(computed.pixel_height <= MAX_BACKING_DIM);
            assert!(
                computed.pixel_width * computed.pixel_height <= MAX_BACKING_PIXELS,
                "pixel budget exceeded for ({width}, {height}, {scale})"
            );
            for value in [computed.scale_x, computed.scale_y, computed.contents_scale] {
                assert!(value.is_finite() && value > 0.0);
            }
        }
    }

    #[test]
    fn backing_action_reuses_only_matching_dimensions() {
        let target = spec(260.0, 328.0, 2.0);
        assert_eq!(
            backing_action(None, target),
            BackingAction::Allocate {
                width: 520,
                height: 656
            }
        );
        assert_eq!(
            backing_action(Some((520, 656)), target),
            BackingAction::Reuse
        );
        assert_eq!(
            backing_action(Some((521, 656)), target),
            BackingAction::Allocate {
                width: 520,
                height: 656
            }
        );
        assert_eq!(
            backing_action(Some((520, 657)), target),
            BackingAction::Allocate {
                width: 520,
                height: 656
            }
        );

        let scale_changed = spec(260.0, 328.0, 1.0);
        assert_eq!(
            backing_action(Some((520, 656)), scale_changed),
            BackingAction::Allocate {
                width: 260,
                height: 328
            }
        );
    }

    struct Tracked {
        _dimensions: (usize, usize),
        live: Rc<Cell<usize>>,
        peak: Rc<Cell<usize>>,
    }

    impl Tracked {
        fn new(dimensions: (usize, usize), live: Rc<Cell<usize>>, peak: Rc<Cell<usize>>) -> Self {
            let count = live.get() + 1;
            live.set(count);
            if count > peak.get() {
                peak.set(count);
            }
            Self {
                _dimensions: dimensions,
                live,
                peak,
            }
        }
    }

    impl Drop for Tracked {
        fn drop(&mut self) {
            let count = self.live.get();
            assert!(count > 0);
            self.live.set(count - 1);
            let _ = &self.peak;
        }
    }

    fn new_tracker() -> (Rc<Cell<usize>>, Rc<Cell<usize>>) {
        (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)))
    }

    #[test]
    fn slot_reuses_same_size_without_calling_create() {
        let (live, peak) = new_tracker();
        let mut slot: BackingSlot<Tracked> = BackingSlot::new();
        let mut calls = 0u32;

        {
            let value = slot.get_or_create(spec(100.0, 100.0, 1.0), |width, height| {
                calls += 1;
                Some(Tracked::new(
                    (width, height),
                    Rc::clone(&live),
                    Rc::clone(&peak),
                ))
            });
            assert!(value.is_some());
        }
        assert_eq!(calls, 1);
        assert_eq!(live.get(), 1);

        {
            let value = slot.get_or_create(spec(100.0, 100.0, 1.0), |width, height| {
                calls += 1;
                Some(Tracked::new(
                    (width, height),
                    Rc::clone(&live),
                    Rc::clone(&peak),
                ))
            });
            assert!(value.is_some());
        }
        assert_eq!(calls, 1);
        assert_eq!(slot.dimensions(), Some((100, 100)));
        assert_eq!(live.get(), 1);
        assert_eq!(peak.get(), 1);
    }

    #[test]
    fn slot_drops_old_value_before_creating_new_one() {
        let (live, peak) = new_tracker();
        let mut slot: BackingSlot<Tracked> = BackingSlot::new();
        let mut saw_live_before_create = None;

        {
            let _ = slot.get_or_create(spec(100.0, 100.0, 1.0), |width, height| {
                Some(Tracked::new(
                    (width, height),
                    Rc::clone(&live),
                    Rc::clone(&peak),
                ))
            });
        }
        assert_eq!(live.get(), 1);

        {
            let _ = slot.get_or_create(spec(120.0, 140.0, 1.0), |width, height| {
                saw_live_before_create = Some(live.get());
                Some(Tracked::new(
                    (width, height),
                    Rc::clone(&live),
                    Rc::clone(&peak),
                ))
            });
        }
        assert_eq!(saw_live_before_create, Some(0));
        assert_eq!(live.get(), 1);
        assert!(peak.get() <= 1);
        assert_eq!(slot.dimensions(), Some((120, 140)));
    }

    #[test]
    fn slot_becomes_empty_when_create_returns_none() {
        let (live, peak) = new_tracker();
        let mut slot: BackingSlot<Tracked> = BackingSlot::new();
        {
            let _ = slot.get_or_create(spec(100.0, 100.0, 1.0), |width, height| {
                Some(Tracked::new(
                    (width, height),
                    Rc::clone(&live),
                    Rc::clone(&peak),
                ))
            });
        }
        assert_eq!(live.get(), 1);

        let result = slot.get_or_create(spec(200.0, 200.0, 1.0), |_width, _height| None);
        assert!(result.is_none());
        assert_eq!(slot.dimensions(), None);
        assert_eq!(live.get(), 0);
        assert_eq!(peak.get(), 1);
    }

    #[test]
    fn slot_get_returns_the_kept_value_without_creating() {
        let mut slot: BackingSlot<u32> = BackingSlot::new();
        assert!(slot.get().is_none());
        slot.get_or_create(spec(10.0, 10.0, 1.0), |_, _| Some(7));
        assert_eq!(slot.get(), Some(&7));
        slot.clear();
        assert!(slot.get().is_none());
    }

    #[test]
    fn slot_clear_drops_value_immediately() {
        let (live, peak) = new_tracker();
        let mut slot: BackingSlot<Tracked> = BackingSlot::new();
        {
            let _ = slot.get_or_create(spec(100.0, 100.0, 1.0), |width, height| {
                Some(Tracked::new(
                    (width, height),
                    Rc::clone(&live),
                    Rc::clone(&peak),
                ))
            });
        }
        assert_eq!(live.get(), 1);
        slot.clear();
        assert_eq!(live.get(), 0);
        assert_eq!(slot.dimensions(), None);
        assert_eq!(peak.get(), 1);
    }

    #[test]
    fn slot_keeps_peak_at_most_one_across_many_resizes() {
        let (live, peak) = new_tracker();
        let mut slot: BackingSlot<Tracked> = BackingSlot::new();

        for index in 0..50 {
            let width = 100.0 + index as f64;
            let height = 200.0 + index as f64;
            {
                let value =
                    slot.get_or_create(spec(width, height, 1.0), |pixel_width, pixel_height| {
                        assert_eq!(live.get(), 0);
                        Some(Tracked::new(
                            (pixel_width, pixel_height),
                            Rc::clone(&live),
                            Rc::clone(&peak),
                        ))
                    });
                assert!(value.is_some());
            }
            assert_eq!(live.get(), 1);
            assert!(peak.get() <= 1);
            assert_eq!(
                slot.dimensions(),
                Some(((width as usize), (height as usize)))
            );
        }

        assert_eq!(peak.get(), 1);
        slot.clear();
        assert_eq!(live.get(), 0);
    }
}
