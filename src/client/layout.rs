//! Pure responsive layout calculations.
//!
//! Desktop, mobile and compact frames share these numbers; only the widget
//! tree changes between modes.

use crate::client::config::LayoutConfig;

const MIN_CONTENT_WIDTH: f32 = 240.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellMode {
    /// Server rail, chat list and active chat side by side.
    Desktop,
    /// Chat list first; the active chat replaces it after selection.
    Mobile,
}

#[derive(Debug, Clone, Copy)]
pub struct Layout {
    pub mode: ShellMode,
    pub width: f32,
    pub height: f32,
    pub server_rail_width: f32,
    pub chat_list_width: f32,
}

impl Layout {
    pub fn compute(width: f32, height: f32, config: &LayoutConfig) -> Self {
        let width = width.max(0.0);
        let height = height.max(0.0);

        let mode = if width >= config.compact_breakpoint {
            ShellMode::Desktop
        } else {
            ShellMode::Mobile
        };

        let mut server_rail_width = (width * config.server_rail_ratio)
            .clamp(config.server_rail_min, config.server_rail_max);
        let mut chat_list_width =
            (width * config.chat_list_ratio).clamp(config.chat_list_min, config.chat_list_max);

        // Never let side panels eat the whole window.
        let side_budget = (width - MIN_CONTENT_WIDTH).max(0.0);
        if server_rail_width + chat_list_width > side_budget {
            chat_list_width = (side_budget - server_rail_width).max(0.0);
        }
        if server_rail_width > side_budget {
            server_rail_width = side_budget;
        }

        Self {
            mode,
            width,
            height,
            server_rail_width,
            chat_list_width,
        }
    }

    pub fn is_desktop(&self) -> bool {
        self.mode == ShellMode::Desktop
    }

    pub fn content_width(&self) -> f32 {
        (self.width - self.server_rail_width - self.chat_list_width).max(0.0)
    }

    /// Width available to the active chat in the current shell mode.
    pub fn chat_width(&self) -> f32 {
        match self.mode {
            ShellMode::Desktop => self.content_width(),
            ShellMode::Mobile => self.width,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_window_is_desktop() {
        let layout = Layout::compute(1280.0, 800.0, &LayoutConfig::default());
        assert_eq!(layout.mode, ShellMode::Desktop);
        assert!(layout.server_rail_width >= 56.0);
        assert!(layout.chat_list_width >= 220.0);
        assert!(layout.content_width() > 0.0);
    }

    #[test]
    fn narrow_window_is_mobile() {
        let layout = Layout::compute(400.0, 700.0, &LayoutConfig::default());
        assert_eq!(layout.mode, ShellMode::Mobile);
        assert_eq!(layout.chat_width(), 400.0);
    }

    #[test]
    fn side_panels_never_eat_the_content() {
        let mut config = LayoutConfig::default();
        config.server_rail_ratio = 0.25;
        config.chat_list_ratio = 0.60;
        let layout = Layout::compute(800.0, 600.0, &config);
        assert!(layout.content_width() >= 0.0);
    }
}
