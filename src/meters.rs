//! The only custom-drawn piece of the menu: name, CPU, RAM, disk and problems of one VPS.

use crate::alerts::Health;
use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::cell::RefCell;

const WIDTH: f64 = 320.0;
const MARGIN: f64 = 16.0;
const HEADER: f64 = 26.0;
const ROW: f64 = 21.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Meter {
    pub label: &'static str,
    pub percent: Option<f64>,
    pub detail: String,
    pub health: Health,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Meters {
    pub name: String,
    pub note: String,
    pub rows: Vec<Meter>,
    pub problems: Vec<(Health, String)>,
}

define_class!(
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[name = "VPSMetersView"]
    #[ivars = RefCell<Meters>]
    pub struct MetersView;

    impl MetersView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            self.draw(&self.ivars().borrow());
        }
    }
);

impl Meters {
    /// Lines below the name; the view has to be created again when it changes.
    pub fn line_count(&self) -> usize {
        self.rows.len() + self.problems.len()
    }
}

impl MetersView {
    pub fn new(meters: Meters, mtm: MainThreadMarker) -> Retained<Self> {
        let height = HEADER + ROW * meters.line_count() as f64 + 4.0;
        let frame = NSRect::new(NSPoint::ZERO, NSSize::new(WIDTH, height));
        let this = Self::alloc(mtm).set_ivars(RefCell::new(Meters::default()));
        let view: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        view.setAccessibilityElement(true);
        view.setAccessibilityRole(Some(unsafe { NSAccessibilityStaticTextRole }));
        view.set(meters);
        view
    }

    pub fn set(&self, meters: Meters) {
        if *self.ivars().borrow() == meters {
            return;
        }
        let mut spoken = format!("{}. {}", meters.name, meters.note);
        for row in &meters.rows {
            spoken += &format!(". {}: {} {}", row.label, percent_text(row.percent), row.detail);
        }
        for (_, problem) in &meters.problems {
            spoken += &format!(". {problem}");
        }
        // Long messages are cut when drawn.
        let full = meters.problems.iter().map(|(_, p)| p.as_str()).collect::<Vec<_>>().join("\n");
        self.setToolTip(if full.is_empty() { None } else { Some(NSString::from_str(&full)) }.as_deref());
        self.setAccessibilityLabel(Some(&NSString::from_str(&spoken)));
        self.ivars().replace(meters);
        self.setNeedsDisplay(true);
    }

    fn draw(&self, meters: &Meters) {
        let right = self.bounds().size.width - MARGIN;
        let (primary, secondary) = (NSColor::labelColor(), NSColor::secondaryLabelColor());
        let bold = NSFont::systemFontOfSize_weight(13.0, unsafe { NSFontWeightSemibold });
        let small = NSFont::monospacedDigitSystemFontOfSize_weight(11.0, unsafe { NSFontWeightRegular });
        let digits = NSFont::monospacedDigitSystemFontOfSize_weight(12.0, unsafe { NSFontWeightMedium });

        let note = styled(&meters.note, &small, &secondary);
        let note_width = note.size().width;
        let name_width = right - MARGIN - note_width - 8.0;
        styled(&meters.name, &bold, &primary).drawInRect(NSRect::new(NSPoint::new(MARGIN, 4.0), NSSize::new(name_width, 17.0)));
        note.drawAtPoint(NSPoint::new(right - note_width, 6.0));

        for (i, row) in meters.rows.iter().enumerate() {
            let y = HEADER + ROW * i as f64;
            styled(row.label, &small, &secondary).drawAtPoint(NSPoint::new(MARGIN, y + 2.0));
            let (left, width) = (MARGIN + 42.0, right - MARGIN - 42.0 - 142.0);
            let track = NSRect::new(NSPoint::new(left, y + 7.0), NSSize::new(width, 5.0));
            fill(track, &NSColor::quaternaryLabelColor());
            if let Some(percent) = row.percent {
                let mut bar = track;
                // Never thinner than its rounded ends.
                bar.size.width = (width * percent / 100.0).max(5.0);
                fill(bar, &health_color(row.health).unwrap_or_else(NSColor::controlAccentColor));
            }
            let percent = styled(&percent_text(row.percent), &digits, &primary);
            percent.drawAtPoint(NSPoint::new(left + width + 46.0 - percent.size().width, y + 1.0));
            let detail = styled(&row.detail, &small, &secondary);
            detail.drawAtPoint(NSPoint::new(right - detail.size().width, y + 2.0));
        }

        for (i, (health, text)) in meters.problems.iter().enumerate() {
            let y = HEADER + ROW * (meters.rows.len() + i) as f64;
            let color = health_color(*health).unwrap_or(secondary.clone());
            let text = styled(&format!("⚠\u{FE0E} {text}"), &small, &color);
            text.drawInRect(NSRect::new(NSPoint::new(MARGIN, y + 2.0), NSSize::new(right - MARGIN, 15.0)));
        }
    }
}

fn percent_text(percent: Option<f64>) -> String {
    percent.map_or("–".into(), |p| format!("{p:.0} %"))
}

fn fill(rect: NSRect, color: &NSColor) {
    color.setFill();
    let radius = rect.size.height / 2.0;
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect, radius, radius).fill();
}

/// `None` when nothing needs attention.
pub fn health_color(health: Health) -> Option<Retained<NSColor>> {
    match health {
        Health::Critical => Some(NSColor::systemRedColor()),
        Health::Warning => Some(NSColor::systemOrangeColor()),
        Health::Healthy | Health::Unknown => None,
    }
}

pub fn styled(text: &str, font: &NSFont, color: &NSColor) -> Retained<NSAttributedString> {
    let paragraph = NSMutableParagraphStyle::new();
    paragraph.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    let (font_key, color_key, paragraph_key) =
        unsafe { (NSFontAttributeName, NSForegroundColorAttributeName, NSParagraphStyleAttributeName) };
    let attributes = NSDictionary::<NSString, objc2::runtime::AnyObject>::from_slices(
        &[font_key, color_key, paragraph_key],
        &[font.as_ref(), color.as_ref(), paragraph.as_ref()],
    );
    unsafe { NSAttributedString::new_with_attributes(&NSString::from_str(text), &attributes) }
}
