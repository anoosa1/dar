//! A web page that runs in a browser on the PC, seen and used from a page of Dar.
//!
//! Pictures go over the connections that already exist, and a new one only when one arrived.
//! So a slow connection shows fewer pictures, not old ones.

use serde::{Deserialize, Serialize};

/// Modifier keys, as Chromium counts them.
pub const ALT: u8 = 1;
pub const CTRL: u8 = 2;
pub const META: u8 = 4;
pub const SHIFT: u8 = 8;

/// How large the page is, and as what it presents itself.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Screen {
    /// In CSS pixels.
    pub width: u32,
    pub height: u32,
    /// Pixels of the picture per CSS pixel.
    pub scale: f64,
    /// A phone, with touch.
    pub mobile: bool,
    pub dark: bool,
}

impl Default for Screen {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 800,
            scale: 1.0,
            mobile: false,
            dark: false,
        }
    }
}

impl Screen {
    pub fn valid(self) -> Self {
        Self {
            width: self.width.clamp(200, 3000),
            height: self.height.clamp(200, 3000),
            scale: self.scale.clamp(0.5, 3.0),
            ..self
        }
    }
}

/// What the user does. Positions are in CSS pixels of the page's window.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum PreviewAct {
    /// Someone looks: send pictures. With no screen it stays as it is. A preview that opens
    /// later is shown as well.
    Show {
        #[serde(default)]
        screen: Option<Screen>,
    },
    /// Nobody looks any more.
    Hide,
    /// A picture arrived.
    Seen,
    /// Ends the preview.
    Close,
    Open {
        url: String,
    },
    Back,
    Forward,
    Reload,
    Move {
        x: f64,
        y: f64,
        /// The left button is held.
        #[serde(default)]
        held: bool,
        #[serde(default)]
        modifiers: u8,
    },
    Press {
        x: f64,
        y: f64,
        button: Button,
        down: bool,
        /// 2 for the second click of a double click.
        clicks: u8,
        #[serde(default)]
        modifiers: u8,
    },
    Wheel {
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
        #[serde(default)]
        modifiers: u8,
    },
    Key {
        down: bool,
        key: String,
        code: String,
        key_code: u32,
        /// What it types, if anything.
        #[serde(default)]
        text: String,
        #[serde(default)]
        modifiers: u8,
    },
    /// Pasted, or from a phone's keyboard.
    Text {
        text: String,
    },
    /// Answers `PreviewEvent::Copied` with the selected text.
    Copy,
    /// The element at a place. `Picked` answers.
    Pick {
        x: f64,
        y: f64,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Button {
    #[default]
    Left,
    Middle,
    Right,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PreviewState {
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub back: bool,
    pub forward: bool,
    pub screen: Screen,
    /// Why the page did not load.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum PreviewEvent {
    State {
        state: PreviewState,
    },
    /// A JPEG in Base64.
    Picture {
        data: String,
    },
    Copied {
        text: String,
    },
    Picked {
        element: Option<Element>,
    },
    /// Nothing is open.
    Closed,
}

/// An element the user points at for the agent.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Element {
    pub selector: String,
    /// Its tag and what it says.
    pub label: String,
    /// Its own tag with a part of its content.
    pub html: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// A local web server that belongs to the thread's folder.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalServer {
    pub port: u16,
    /// The program's name.
    pub name: String,
}
