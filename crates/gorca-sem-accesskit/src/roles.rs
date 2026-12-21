// SPDX-License-Identifier: GPL-3.0-or-later
//! Contract v1 role names to the gorca model (ADR-0014 section 6.2).
//!
//! The table is data: every contract role is either in [`MAPPED_ROLES`] or in
//! [`UNMAPPED_ROLES`] with an explicit reason. Unknown names map to `Role::Unknown` +
//! `SemRole::Unknown` and raise [`Notes::UNMAPPED_ENGINE_ROLE`] (C-4). The coverage tests check
//! that the two lists are disjoint, sorted and complete.

use gorca_model::Role;
use gorca_model::sem::{Notes, SemRole};

/// One mapped contract role.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct RoleRow {
    pub name: &'static str,
    pub role: Role,
    pub sem_role: SemRole,
}

/// Every contract role that maps to a model role, sorted by `name` (binary search at runtime).
pub const MAPPED_ROLES: &[RoleRow] = &[
    RoleRow {
        name: "alert",
        role: Role::Alert,
        sem_role: SemRole::Alert,
    },
    RoleRow {
        name: "alert_dialog",
        role: Role::Dialog,
        sem_role: SemRole::AlertDialog,
    },
    RoleRow {
        name: "application",
        role: Role::Application,
        sem_role: SemRole::Application,
    },
    RoleRow {
        name: "article",
        role: Role::Landmark,
        sem_role: SemRole::Article,
    },
    RoleRow {
        name: "banner",
        role: Role::Landmark,
        sem_role: SemRole::Banner,
    },
    RoleRow {
        name: "blockquote",
        role: Role::Paragraph,
        sem_role: SemRole::Blockquote,
    },
    RoleRow {
        name: "button",
        role: Role::Button,
        sem_role: SemRole::Button,
    },
    RoleRow {
        name: "caption",
        role: Role::Label,
        sem_role: SemRole::Caption,
    },
    RoleRow {
        name: "cell",
        role: Role::Cell,
        sem_role: SemRole::Cell,
    },
    RoleRow {
        name: "check_box",
        role: Role::CheckBox,
        sem_role: SemRole::Checkbox,
    },
    RoleRow {
        name: "code",
        role: Role::StaticText,
        sem_role: SemRole::Code,
    },
    RoleRow {
        name: "column_header",
        role: Role::ColumnHeader,
        sem_role: SemRole::ColumnHeader,
    },
    RoleRow {
        name: "combo_box",
        role: Role::ComboBox,
        sem_role: SemRole::Combobox,
    },
    RoleRow {
        name: "comment",
        role: Role::Label,
        sem_role: SemRole::Comment,
    },
    RoleRow {
        name: "complementary",
        role: Role::Landmark,
        sem_role: SemRole::Complementary,
    },
    RoleRow {
        name: "content_deletion",
        role: Role::StaticText,
        sem_role: SemRole::Deletion,
    },
    RoleRow {
        name: "content_info",
        role: Role::Landmark,
        sem_role: SemRole::ContentInfo,
    },
    RoleRow {
        name: "content_insertion",
        role: Role::StaticText,
        sem_role: SemRole::Insertion,
    },
    RoleRow {
        name: "date_input",
        role: Role::TextEntry,
        sem_role: SemRole::TextBox,
    },
    RoleRow {
        name: "date_time_input",
        role: Role::TextEntry,
        sem_role: SemRole::TextBox,
    },
    RoleRow {
        name: "default_button",
        role: Role::Button,
        sem_role: SemRole::Button,
    },
    RoleRow {
        name: "definition",
        role: Role::Paragraph,
        sem_role: SemRole::Definition,
    },
    RoleRow {
        name: "description_list",
        role: Role::List,
        sem_role: SemRole::DescriptionList,
    },
    RoleRow {
        name: "description_list_detail",
        role: Role::Paragraph,
        sem_role: SemRole::Paragraph,
    },
    RoleRow {
        name: "description_list_term",
        role: Role::Label,
        sem_role: SemRole::Term,
    },
    RoleRow {
        name: "details",
        role: Role::Panel,
        sem_role: SemRole::Details,
    },
    RoleRow {
        name: "dialog",
        role: Role::Dialog,
        sem_role: SemRole::Dialog,
    },
    RoleRow {
        name: "document",
        role: Role::Document,
        sem_role: SemRole::Document,
    },
    RoleRow {
        name: "emphasis",
        role: Role::StaticText,
        sem_role: SemRole::Emphasis,
    },
    RoleRow {
        name: "feed",
        role: Role::List,
        sem_role: SemRole::Feed,
    },
    RoleRow {
        name: "figure",
        role: Role::Image,
        sem_role: SemRole::Figure,
    },
    RoleRow {
        name: "footer",
        role: Role::Landmark,
        sem_role: SemRole::ContentInfo,
    },
    RoleRow {
        name: "form",
        role: Role::Panel,
        sem_role: SemRole::Form,
    },
    RoleRow {
        name: "frame",
        role: Role::Window,
        sem_role: SemRole::Window,
    },
    RoleRow {
        name: "generic",
        role: Role::Panel,
        sem_role: SemRole::Generic,
    },
    RoleRow {
        name: "generic_container",
        role: Role::Panel,
        sem_role: SemRole::Generic,
    },
    RoleRow {
        name: "graphic",
        role: Role::Image,
        sem_role: SemRole::Img,
    },
    RoleRow {
        name: "grid",
        role: Role::Table,
        sem_role: SemRole::Grid,
    },
    RoleRow {
        name: "grid_cell",
        role: Role::Cell,
        sem_role: SemRole::GridCell,
    },
    RoleRow {
        name: "group",
        role: Role::Panel,
        sem_role: SemRole::Group,
    },
    RoleRow {
        name: "heading",
        role: Role::Heading,
        sem_role: SemRole::Heading,
    },
    RoleRow {
        name: "iframe",
        role: Role::Document,
        sem_role: SemRole::Iframe,
    },
    RoleRow {
        name: "image",
        role: Role::Image,
        sem_role: SemRole::Img,
    },
    RoleRow {
        name: "image_map",
        role: Role::Image,
        sem_role: SemRole::Img,
    },
    RoleRow {
        name: "image_map_link",
        role: Role::Link,
        sem_role: SemRole::Link,
    },
    RoleRow {
        name: "img",
        role: Role::Image,
        sem_role: SemRole::Img,
    },
    RoleRow {
        name: "label",
        role: Role::Label,
        sem_role: SemRole::StaticText,
    },
    RoleRow {
        name: "landmark",
        role: Role::Landmark,
        sem_role: SemRole::Region,
    },
    RoleRow {
        name: "legend",
        role: Role::Label,
        sem_role: SemRole::Caption,
    },
    RoleRow {
        name: "link",
        role: Role::Link,
        sem_role: SemRole::Link,
    },
    RoleRow {
        name: "list",
        role: Role::List,
        sem_role: SemRole::List,
    },
    RoleRow {
        name: "list_box",
        role: Role::List,
        sem_role: SemRole::Listbox,
    },
    RoleRow {
        name: "list_item",
        role: Role::ListItem,
        sem_role: SemRole::ListItem,
    },
    RoleRow {
        name: "log",
        role: Role::StatusBar,
        sem_role: SemRole::Log,
    },
    RoleRow {
        name: "main",
        role: Role::Landmark,
        sem_role: SemRole::Main,
    },
    RoleRow {
        name: "mark",
        role: Role::StaticText,
        sem_role: SemRole::Mark,
    },
    RoleRow {
        name: "marquee",
        role: Role::Label,
        sem_role: SemRole::Marquee,
    },
    RoleRow {
        name: "math",
        role: Role::Label,
        sem_role: SemRole::Math,
    },
    RoleRow {
        name: "menu",
        role: Role::Menu,
        sem_role: SemRole::Menu,
    },
    RoleRow {
        name: "menu_bar",
        role: Role::MenuBar,
        sem_role: SemRole::Menubar,
    },
    RoleRow {
        name: "menu_item",
        role: Role::MenuItem,
        sem_role: SemRole::MenuItem,
    },
    RoleRow {
        name: "menu_item_check_box",
        role: Role::CheckBox,
        sem_role: SemRole::MenuItemCheckbox,
    },
    RoleRow {
        name: "menu_item_radio",
        role: Role::RadioButton,
        sem_role: SemRole::MenuItemRadio,
    },
    RoleRow {
        name: "menu_list_option",
        role: Role::MenuItem,
        sem_role: SemRole::Option,
    },
    RoleRow {
        name: "menu_list_popup",
        role: Role::Menu,
        sem_role: SemRole::Menu,
    },
    RoleRow {
        name: "meter",
        role: Role::ProgressBar,
        sem_role: SemRole::Meter,
    },
    RoleRow {
        name: "multiline_text_input",
        role: Role::TextEntry,
        sem_role: SemRole::TextBox,
    },
    RoleRow {
        name: "navigation",
        role: Role::Landmark,
        sem_role: SemRole::Navigation,
    },
    RoleRow {
        name: "none",
        role: Role::Panel,
        sem_role: SemRole::Presentation,
    },
    RoleRow {
        name: "note",
        role: Role::Label,
        sem_role: SemRole::Note,
    },
    RoleRow {
        name: "option",
        role: Role::ListItem,
        sem_role: SemRole::Option,
    },
    RoleRow {
        name: "outline",
        role: Role::Tree,
        sem_role: SemRole::Tree,
    },
    RoleRow {
        name: "pane",
        role: Role::Panel,
        sem_role: SemRole::Group,
    },
    RoleRow {
        name: "paragraph",
        role: Role::Paragraph,
        sem_role: SemRole::Paragraph,
    },
    RoleRow {
        name: "password_input",
        role: Role::PasswordEntry,
        sem_role: SemRole::PasswordBox,
    },
    RoleRow {
        name: "pop_up_button",
        role: Role::ComboBox,
        sem_role: SemRole::Combobox,
    },
    RoleRow {
        name: "popup_menu",
        role: Role::Menu,
        sem_role: SemRole::Menu,
    },
    RoleRow {
        name: "progress_indicator",
        role: Role::ProgressBar,
        sem_role: SemRole::ProgressBar,
    },
    RoleRow {
        name: "radio_button",
        role: Role::RadioButton,
        sem_role: SemRole::Radio,
    },
    RoleRow {
        name: "radio_group",
        role: Role::Panel,
        sem_role: SemRole::RadioGroup,
    },
    RoleRow {
        name: "region",
        role: Role::Landmark,
        sem_role: SemRole::Region,
    },
    RoleRow {
        name: "root_web_area",
        role: Role::DocumentWeb,
        sem_role: SemRole::DocumentWeb,
    },
    RoleRow {
        name: "row",
        role: Role::Row,
        sem_role: SemRole::Row,
    },
    RoleRow {
        name: "row_container",
        role: Role::Row,
        sem_role: SemRole::RowGroup,
    },
    RoleRow {
        name: "row_group",
        role: Role::Row,
        sem_role: SemRole::RowGroup,
    },
    RoleRow {
        name: "row_header",
        role: Role::RowHeader,
        sem_role: SemRole::RowHeader,
    },
    RoleRow {
        name: "scroll_bar",
        role: Role::Slider,
        sem_role: SemRole::Scrollbar,
    },
    RoleRow {
        name: "search",
        role: Role::Landmark,
        sem_role: SemRole::Search,
    },
    RoleRow {
        name: "search_input",
        role: Role::TextEntry,
        sem_role: SemRole::SearchBox,
    },
    RoleRow {
        name: "section",
        role: Role::Panel,
        sem_role: SemRole::Group,
    },
    RoleRow {
        name: "separator",
        role: Role::Separator,
        sem_role: SemRole::Separator,
    },
    RoleRow {
        name: "slider",
        role: Role::Slider,
        sem_role: SemRole::Slider,
    },
    RoleRow {
        name: "spin_button",
        role: Role::SpinButton,
        sem_role: SemRole::SpinButton,
    },
    RoleRow {
        name: "splitter",
        role: Role::Separator,
        sem_role: SemRole::Separator,
    },
    RoleRow {
        name: "static_text",
        role: Role::StaticText,
        sem_role: SemRole::StaticText,
    },
    RoleRow {
        name: "status",
        role: Role::StatusBar,
        sem_role: SemRole::Status,
    },
    RoleRow {
        name: "strong",
        role: Role::StaticText,
        sem_role: SemRole::Strong,
    },
    RoleRow {
        name: "subscript",
        role: Role::StaticText,
        sem_role: SemRole::Subscript,
    },
    RoleRow {
        name: "suggestion",
        role: Role::Label,
        sem_role: SemRole::Suggestion,
    },
    RoleRow {
        name: "superscript",
        role: Role::StaticText,
        sem_role: SemRole::Superscript,
    },
    RoleRow {
        name: "switch",
        role: Role::Switch,
        sem_role: SemRole::Switch,
    },
    RoleRow {
        name: "tab",
        role: Role::Tab,
        sem_role: SemRole::Tab,
    },
    RoleRow {
        name: "tab_list",
        role: Role::TabList,
        sem_role: SemRole::TabList,
    },
    RoleRow {
        name: "tab_panel",
        role: Role::Panel,
        sem_role: SemRole::TabPanel,
    },
    RoleRow {
        name: "table",
        role: Role::Table,
        sem_role: SemRole::Table,
    },
    RoleRow {
        name: "term",
        role: Role::Label,
        sem_role: SemRole::Term,
    },
    RoleRow {
        name: "terminal",
        role: Role::Terminal,
        sem_role: SemRole::Terminal,
    },
    RoleRow {
        name: "text_input",
        role: Role::TextEntry,
        sem_role: SemRole::TextBox,
    },
    RoleRow {
        name: "time",
        role: Role::Label,
        sem_role: SemRole::Time,
    },
    RoleRow {
        name: "time_input",
        role: Role::TextEntry,
        sem_role: SemRole::TextBox,
    },
    RoleRow {
        name: "timer",
        role: Role::Label,
        sem_role: SemRole::Timer,
    },
    RoleRow {
        name: "title_bar",
        role: Role::Toolbar,
        sem_role: SemRole::Toolbar,
    },
    RoleRow {
        name: "toggle_button",
        role: Role::ToggleButton,
        sem_role: SemRole::Button,
    },
    RoleRow {
        name: "toolbar",
        role: Role::Toolbar,
        sem_role: SemRole::Toolbar,
    },
    RoleRow {
        name: "tooltip",
        role: Role::Label,
        sem_role: SemRole::Tooltip,
    },
    RoleRow {
        name: "tree",
        role: Role::Tree,
        sem_role: SemRole::Tree,
    },
    RoleRow {
        name: "tree_grid",
        role: Role::Table,
        sem_role: SemRole::TreeGrid,
    },
    RoleRow {
        name: "tree_item",
        role: Role::TreeItem,
        sem_role: SemRole::TreeItem,
    },
    RoleRow {
        name: "video",
        role: Role::Image,
        sem_role: SemRole::Img,
    },
    RoleRow {
        name: "web_document",
        role: Role::DocumentWeb,
        sem_role: SemRole::DocumentWeb,
    },
    RoleRow {
        name: "web_view",
        role: Role::DocumentWeb,
        sem_role: SemRole::DocumentWeb,
    },
    RoleRow {
        name: "window",
        role: Role::Window,
        sem_role: SemRole::Window,
    },
];

/// The documented unmapped contract roles (M-10 analogue, ADR-0014 section 6.2).
pub const UNMAPPED_ROLES: &[(&str, &str)] = &[
    ("annotation", "no model role: annotation container"),
    ("audio", "no model role: audio media element"),
    (
        "color_well",
        "no model role: a colour picker has no semantic equivalent",
    ),
    ("embedded_object", "no model role: embedded plugin surface"),
    (
        "graphics_document",
        "no model role: AccessKit graphics document layer",
    ),
    (
        "graphics_object",
        "no model role: AccessKit graphics object layer",
    ),
    (
        "graphics_symbol",
        "no model role: AccessKit graphics symbol layer",
    ),
    (
        "inline_text_box",
        "text run: flattened into its container, never a node",
    ),
    ("mathml_fraction", "no model role: AccessKit MathML role"),
    ("mathml_identifier", "no model role: AccessKit MathML role"),
    ("mathml_math", "no model role: AccessKit MathML role"),
    ("mathml_number", "no model role: AccessKit MathML role"),
    ("mathml_operator", "no model role: AccessKit MathML role"),
    ("mathml_over", "no model role: AccessKit MathML role"),
    ("mathml_root", "no model role: AccessKit MathML role"),
    ("mathml_row", "no model role: AccessKit MathML role"),
    ("mathml_scripted", "no model role: AccessKit MathML role"),
    ("mathml_square_root", "no model role: AccessKit MathML role"),
    ("mathml_sub", "no model role: AccessKit MathML role"),
    ("mathml_sup", "no model role: AccessKit MathML role"),
    ("mathml_table", "no model role: AccessKit MathML role"),
    ("mathml_table_cell", "no model role: AccessKit MathML role"),
    ("mathml_table_row", "no model role: AccessKit MathML role"),
    ("mathml_text", "no model role: AccessKit MathML role"),
    ("mathml_under", "no model role: AccessKit MathML role"),
    ("plugin_object", "no model role: embedded plugin surface"),
    ("ruby", "no model role: ruby annotation container"),
    ("ruby_annotation", "no model role: ruby annotation"),
    (
        "text_run",
        "text run: flattened into its container, never a node",
    ),
];

/// The model mapping and derived traits of one contract role name.
#[allow(clippy::struct_excessive_bools)] // independent disposition traits of one role row
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct RoleInfo {
    pub role: Role,
    pub sem_role: SemRole,
    /// Unknown to the table or on the documented unmapped list.
    pub unmapped: bool,
    /// The toolkit's secret role (X-1).
    pub secret: bool,
    /// An editable text field role (`text_input`, `search_input`, `password_input`, ...).
    pub text_field: bool,
    /// A multiline text field role.
    pub multiline: bool,
    /// Checkable role: `toggled` fills the `check` group.
    pub checkable: bool,
    /// Pressable role: `toggled` fills the `press` group.
    pub pressable: bool,
    /// A role with a selection model: `select` group is applicable.
    pub selectable: bool,
    /// A role that carries a heading/tree level.
    pub level: bool,
    pub notes: Notes,
}

impl RoleInfo {
    /// The role supports the accessible name from content (S3) when the source gave none.
    pub fn takes_name_from_content(self) -> bool {
        self.sem_role.takes_name_from_content()
    }
}

fn info(role: Role, sem_role: SemRole, unmapped: bool) -> RoleInfo {
    RoleInfo {
        role,
        sem_role,
        unmapped,
        secret: sem_role_matches(sem_role, Mode::Secret),
        text_field: sem_role_matches(sem_role, Mode::TextField),
        multiline: false,
        checkable: sem_role_matches(sem_role, Mode::Checkable),
        pressable: sem_role_matches(sem_role, Mode::Pressable),
        selectable: sem_role_matches(sem_role, Mode::Selectable),
        level: sem_role_matches(sem_role, Mode::Level),
        notes: if unmapped {
            Notes::UNMAPPED_ENGINE_ROLE
        } else {
            Notes::default()
        },
    }
}

#[derive(Copy, Clone)]
enum Mode {
    Secret,
    TextField,
    Checkable,
    Pressable,
    Selectable,
    Level,
}

fn sem_role_matches(role: SemRole, mode: Mode) -> bool {
    match mode {
        Mode::Secret => matches!(role, SemRole::PasswordBox),
        Mode::TextField => matches!(
            role,
            SemRole::TextBox | SemRole::SearchBox | SemRole::PasswordBox
        ),
        Mode::Checkable => matches!(
            role,
            SemRole::Checkbox
                | SemRole::Switch
                | SemRole::Radio
                | SemRole::MenuItemCheckbox
                | SemRole::MenuItemRadio
        ),
        Mode::Pressable => matches!(role, SemRole::Button | SemRole::MenuItem),
        Mode::Selectable => matches!(
            role,
            SemRole::Option
                | SemRole::MenuItem
                | SemRole::Tab
                | SemRole::TreeItem
                | SemRole::GridCell
                | SemRole::Cell
                | SemRole::Row
                | SemRole::ColumnHeader
                | SemRole::RowHeader
                | SemRole::ListItem
        ),
        Mode::Level => matches!(
            role,
            SemRole::Heading
                | SemRole::TreeItem
                | SemRole::Row
                | SemRole::Comment
                | SemRole::StaticText
        ),
    }
}

/// Map one raw contract role name. Total: unknown names are `Role::Unknown`,
/// `SemRole::Unknown`, `unmapped = true` and carry [`Notes::UNMAPPED_ENGINE_ROLE`].
pub fn role_of(raw: &str) -> RoleInfo {
    if let Ok(i) = MAPPED_ROLES.binary_search_by(|row| row.name.cmp(raw))
        && let Some(row) = MAPPED_ROLES.get(i)
    {
        let mut out = info(row.role, row.sem_role, false);
        out.multiline = row.name == "multiline_text_input";
        out.pressable = matches!(
            row.name,
            "button" | "default_button" | "toggle_button" | "menu_item"
        );
        out.secret = row.name == "password_input";
        return out;
    }
    info(Role::Unknown, SemRole::Unknown, true)
}

/// True when `raw` is a documented contract role (mapped or explicitly unmapped).
pub fn is_contract_role(raw: &str) -> bool {
    MAPPED_ROLES
        .binary_search_by(|row| row.name.cmp(raw))
        .is_ok()
        || UNMAPPED_ROLES
            .binary_search_by(|row| row.0.cmp(raw))
            .is_ok()
}

/// Every contract role name (mapped and unmapped), sorted, for coverage tests.
pub fn all_contract_roles() -> Vec<&'static str> {
    let mut v: Vec<&'static str> = MAPPED_ROLES
        .iter()
        .map(|r| r.name)
        .chain(UNMAPPED_ROLES.iter().map(|r| r.0))
        .collect();
    v.sort_unstable();
    v
}

/// The model role of a mapped contract role name (for the normaliser).
pub fn mapped_role(raw: &str) -> Option<RoleInfo> {
    if is_contract_role(raw) {
        Some(role_of(raw))
    } else {
        None
    }
}

/// The FNV-1a hash of a raw contract role name, stored in `SrcRecord::raw_role` for logs.
pub fn raw_role_hash(raw: &str) -> u32 {
    let mut h: u32 = 2_166_136_261;
    for b in raw.as_bytes() {
        h ^= u32::from(*b);
        h = h.wrapping_mul(16_777_619);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tables_are_sorted_unique_and_disjoint() {
        for w in MAPPED_ROLES.windows(2) {
            assert!(
                w[0].name < w[1].name,
                "mapped roles unsorted: {:?}",
                w[0].name
            );
        }
        for w in UNMAPPED_ROLES.windows(2) {
            assert!(w[0].0 < w[1].0, "unmapped roles unsorted: {:?}", w[0].0);
        }
        for row in MAPPED_ROLES {
            assert!(
                UNMAPPED_ROLES
                    .binary_search_by(|r| r.0.cmp(row.name))
                    .is_err(),
                "{} is both mapped and unmapped",
                row.name
            );
        }
    }

    #[test]
    fn every_contract_role_is_accounted_for() {
        assert!(!MAPPED_ROLES.is_empty());
        for name in all_contract_roles() {
            let r = role_of(name);
            if r.sem_role == SemRole::Unknown {
                assert!(r.unmapped, "{name} maps to Unknown without unmapped");
                assert!(r.notes.contains(Notes::UNMAPPED_ENGINE_ROLE));
            } else {
                assert!(!r.unmapped, "{name} mapped but flagged unmapped");
            }
        }
        let unknown = role_of("definitely_not_a_role");
        assert_eq!(unknown.role, Role::Unknown);
        assert_eq!(unknown.sem_role, SemRole::Unknown);
        assert!(unknown.unmapped);
        assert_eq!(raw_role_hash("button"), raw_role_hash("button"));
        assert_ne!(raw_role_hash("button"), raw_role_hash("link"));
    }
}
