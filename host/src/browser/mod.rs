//! Bot-isolated headless Chromium engine, CDP bridge, SSRF policy, and human takeover lock.

pub mod cdp;
pub mod lock;
pub mod manager;
pub mod policy;

pub use manager::{BrowserManager, BrowserStream};

use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use std::fmt;

pub const MIN_VIEWPORT_WIDTH: u32 = 320;
pub const MAX_VIEWPORT_WIDTH: u32 = 1280;
pub const MIN_VIEWPORT_HEIGHT: u32 = 240;
pub const MAX_VIEWPORT_HEIGHT: u32 = 800;
pub const DEFAULT_VIEWPORT_WIDTH: u32 = 1280;
pub const DEFAULT_VIEWPORT_HEIGHT: u32 = 720;
pub const MAX_INPUT_TEXT_BYTES: usize = 8 * 1024;

/// Typed errors for browser engine, policy, ownership, and rate limits.
#[derive(Debug)]
pub enum BrowserError {
    BadRequest(String),
    Forbidden(String),
    NotFound(String),
    Conflict(String),
    RateLimited(String),
    Unavailable(String),
    Internal(String),
}

impl BrowserError {
    pub fn status_code(&self) -> StatusCode {
        match self {
            Self::BadRequest(_) => StatusCode::BAD_REQUEST,
            Self::Forbidden(_) => StatusCode::FORBIDDEN,
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::Conflict(_) => StatusCode::CONFLICT,
            Self::RateLimited(_) => StatusCode::TOO_MANY_REQUESTS,
            Self::Unavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
            Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl fmt::Display for BrowserError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadRequest(m)
            | Self::Forbidden(m)
            | Self::NotFound(m)
            | Self::Conflict(m)
            | Self::RateLimited(m)
            | Self::Unavailable(m)
            | Self::Internal(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for BrowserError {}

/// Validated browser viewport dimensions (`320..=1280` x `240..=800`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Viewport {
    pub width: u32,
    pub height: u32,
}

impl Default for Viewport {
    fn default() -> Self {
        Self { width: DEFAULT_VIEWPORT_WIDTH, height: DEFAULT_VIEWPORT_HEIGHT }
    }
}

impl Viewport {
    pub fn validate(width: Option<u32>, height: Option<u32>) -> Result<Self, BrowserError> {
        let w = width.unwrap_or(DEFAULT_VIEWPORT_WIDTH);
        let h = height.unwrap_or(DEFAULT_VIEWPORT_HEIGHT);
        Self::require(w, h)
    }

    pub fn require(width: u32, height: u32) -> Result<Self, BrowserError> {
        if !(MIN_VIEWPORT_WIDTH..=MAX_VIEWPORT_WIDTH).contains(&width) {
            return Err(BrowserError::BadRequest(format!(
                "viewport `width` must be between {MIN_VIEWPORT_WIDTH} and {MAX_VIEWPORT_WIDTH}"
            )));
        }
        if !(MIN_VIEWPORT_HEIGHT..=MAX_VIEWPORT_HEIGHT).contains(&height) {
            return Err(BrowserError::BadRequest(format!(
                "viewport `height` must be between {MIN_VIEWPORT_HEIGHT} and {MAX_VIEWPORT_HEIGHT}"
            )));
        }
        Ok(Self { width, height })
    }
}

/// History navigation actions supported by `browserNavigate`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NavAction {
    Back,
    Forward,
    Reload,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MouseKind {
    Move,
    Down,
    Up,
}

/// Interactive browser input event schema (`browserInput`).
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum BrowserInputEvent {
    Mouse {
        kind: MouseKind,
        x: f64,
        y: f64,
        #[serde(default)]
        button: Option<String>,
        #[serde(default, rename = "clickCount")]
        click_count: Option<u32>,
        #[serde(default)]
        modifiers: Option<u32>,
    },
    Wheel {
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
    },
    Key {
        kind: String,
        key: String,
        code: String,
        #[serde(default)]
        modifiers: Option<u32>,
    },
    Text {
        text: String,
    },
    Paste {
        text: String,
    },
}

impl BrowserInputEvent {
    pub fn validate(&self, viewport: Viewport) -> Result<(), BrowserError> {
        let max_w = f64::from(viewport.width);
        let max_h = f64::from(viewport.height);
        match self {
            Self::Mouse { x, y, button, click_count, modifiers, .. } => {
                validate_coords(*x, *y, max_w, max_h)?;
                if let Some(btn) = button
                    && !matches!(btn.as_str(), "left" | "middle" | "right" | "none")
                {
                    return Err(BrowserError::BadRequest("invalid mouse `button`".into()));
                }
                if click_count.is_some_and(|c| c > 4) {
                    return Err(BrowserError::BadRequest("`clickCount` out of range".into()));
                }
                if modifiers.is_some_and(|m| m > 15) {
                    return Err(BrowserError::BadRequest("invalid `modifiers` bitmask".into()));
                }
            }
            Self::Wheel { x, y, dx, dy } => {
                validate_coords(*x, *y, max_w, max_h)?;
                if !dx.is_finite() || !dy.is_finite() || dx.abs() > 50_000.0 || dy.abs() > 50_000.0 {
                    return Err(BrowserError::BadRequest("wheel delta out of range".into()));
                }
            }
            Self::Key { kind, key, code, modifiers } => {
                if !matches!(kind.as_str(), "down" | "up") {
                    return Err(BrowserError::BadRequest("key `kind` must be `down` or `up`".into()));
                }
                if key.is_empty() || key.len() > 64 || code.is_empty() || code.len() > 64 {
                    return Err(BrowserError::BadRequest("invalid `key` or `code`".into()));
                }
                if modifiers.is_some_and(|m| m > 15) {
                    return Err(BrowserError::BadRequest("invalid `modifiers` bitmask".into()));
                }
            }
            Self::Text { text } | Self::Paste { text } => {
                if text.len() > MAX_INPUT_TEXT_BYTES {
                    return Err(BrowserError::BadRequest(format!(
                        "input text exceeds {MAX_INPUT_TEXT_BYTES} byte limit"
                    )));
                }
            }
        }
        Ok(())
    }
}

fn validate_coords(x: f64, y: f64, max_w: f64, max_h: f64) -> Result<(), BrowserError> {
    if !x.is_finite() || !y.is_finite() || x < 0.0 || y < 0.0 || x > max_w || y > max_h {
        return Err(BrowserError::BadRequest("input coordinates outside viewport".into()));
    }
    Ok(())
}
