//! Fixed foreground shortcuts for the observed executable. Rebuild the same
//! list at dispatch time. Delivery is not proof that the UI accepted a command.
use super::{WindowTarget, platform};
use serde_json::{Value, json};

type Command = (&'static str, &'static str);

fn commands(exe: &str, file_requested: bool) -> Vec<Command> {
    let mut out = Vec::new();
    let exe = exe.to_ascii_lowercase();
    let app = exe.strip_suffix(".exe").unwrap_or(&exe);
    let specific: &[Command] = match app {
        "illustrator" => &[
            ("delete_selected", "delete"),
            ("fit_artboard", "ctrl+0"),
            ("actual_size", "ctrl+1"),
            ("toggle_outline", "ctrl+y"),
            ("toggle_rulers", "ctrl+r"),
            ("smart_guides", "ctrl+u"),
            ("paste_in_front", "ctrl+f"),
            ("paste_behind", "ctrl+b"),
            ("paste_in_place", "ctrl+shift+v"),
            ("group", "ctrl+g"),
            ("ungroup", "ctrl+shift+g"),
            ("make_clip", "ctrl+7"),
            ("release_clip", "ctrl+alt+7"),
            ("make_compound_path", "ctrl+8"),
            ("release_compound_path", "ctrl+alt+8"),
            ("outline_text", "ctrl+shift+o"),
            ("repeat_transform", "ctrl+d"),
            ("deselect", "ctrl+shift+a"),
            ("redo", "ctrl+shift+z"),
        ],
        "photoshop" => &[
            ("fit_canvas", "ctrl+0"),
            ("actual_size", "ctrl+1"),
            ("free_transform", "ctrl+t"),
            ("duplicate_layer_or_selection", "ctrl+j"),
            ("new_layer_dialog", "ctrl+shift+n"),
            ("group", "ctrl+g"),
            ("ungroup", "ctrl+shift+g"),
            ("toggle_clipping", "ctrl+alt+g"),
            ("deselect", "ctrl+d"),
            ("invert_selection", "ctrl+shift+i"),
            ("reselect", "ctrl+shift+d"),
            ("levels_dialog", "ctrl+l"),
            ("curves_dialog", "ctrl+m"),
            ("hue_saturation_dialog", "ctrl+u"),
            ("image_size_dialog", "ctrl+alt+i"),
            ("canvas_size_dialog", "ctrl+alt+c"),
        ],
        "winword" => &[
            ("page_break", "ctrl+enter"),
            ("line_break", "shift+enter"),
            ("new_comment", "ctrl+alt+m"),
            ("toggle_tracking", "ctrl+shift+e"),
            ("show_marks", "ctrl+shift+8"),
            ("heading_1", "ctrl+alt+1"),
            ("heading_2", "ctrl+alt+2"),
            ("heading_3", "ctrl+alt+3"),
            ("normal_style", "ctrl+shift+n"),
            ("bullets", "ctrl+shift+l"),
            ("clear_character_format", "ctrl+space"),
            ("single_spacing", "ctrl+1"),
            ("double_spacing", "ctrl+2"),
            ("justify", "ctrl+j"),
            ("go_to", "ctrl+g"),
            ("spelling", "f7"),
        ],
        "excel" => &[
            ("format_cells", "ctrl+1"),
            ("toggle_filter", "ctrl+shift+l"),
            ("create_table", "ctrl+t"),
            ("go_to", "ctrl+g"),
            ("edit_cell", "f2"),
            ("fill_down", "ctrl+d"),
            ("fill_right", "ctrl+r"),
            ("new_sheet", "shift+f11"),
            ("next_sheet", "ctrl+pagedown"),
            ("previous_sheet", "ctrl+pageup"),
            ("select_row", "shift+space"),
            ("select_column", "ctrl+space"),
            ("insert_chart", "alt+f1"),
            ("recalculate_sheet", "shift+f9"),
            ("percent_format", "ctrl+shift+5"),
        ],
        "powerpnt" => &[
            ("delete_selected", "delete"),
            ("new_slide", "ctrl+m"),
            ("duplicate_selected", "ctrl+d"),
            ("duplicate_slide", "ctrl+shift+d"),
            ("group", "ctrl+g"),
            ("ungroup", "ctrl+shift+g"),
            ("regroup", "ctrl+shift+j"),
            ("selection_pane", "alt+f10"),
            ("new_comment", "ctrl+alt+m"),
            ("show_from_start", "f5"),
            ("show_from_current", "shift+f5"),
            ("next_slide", "pagedown"),
            ("previous_slide", "pageup"),
        ],
        "notepad" => &[
            ("go_to_line", "ctrl+g"),
            ("find_next", "f3"),
            ("find_previous", "shift+f3"),
            ("insert_timestamp", "f5"),
            ("reset_zoom", "ctrl+0"),
        ],
        "code" | "cursor" => &[
            ("go_to_line", "ctrl+g"),
            ("quick_open", "ctrl+p"),
            ("find_next", "f3"),
            ("find_previous", "shift+f3"),
            ("format_document", "shift+alt+f"),
            ("move_line_up", "alt+up"),
            ("move_line_down", "alt+down"),
            ("copy_line_up", "shift+alt+up"),
            ("copy_line_down", "shift+alt+down"),
            ("select_next_match", "ctrl+d"),
            ("select_all_matches", "ctrl+shift+l"),
            ("toggle_wrap", "alt+z"),
        ],
        "mspaint" | "paintapp" => &[
            ("delete_selected", "delete"),
            ("resize_dialog", "ctrl+w"),
            ("properties_dialog", "ctrl+e"),
            ("crop_selection", "ctrl+shift+x"),
            ("toggle_grid", "ctrl+g"),
            ("toggle_rulers", "ctrl+r"),
        ],
        "explorer" => {
            return vec![
                ("new_folder", "ctrl+shift+n"),
                ("rename_selected", "f2"),
                ("properties", "alt+enter"),
                ("search", "ctrl+e"),
                ("address_bar", "alt+d"),
                ("parent_folder", "alt+up"),
                ("back", "alt+left"),
                ("forward", "alt+right"),
                ("preview_pane", "alt+p"),
                ("refresh", "f5"),
                ("details_view", "ctrl+shift+6"),
            ];
        }
        "chrome" | "msedge" => {
            return vec![
                ("find", "ctrl+f"),
                ("find_next", "f3"),
                ("find_previous", "shift+f3"),
                ("reset_zoom", "ctrl+0"),
                ("address_bar", "ctrl+l"),
                ("new_tab", "ctrl+t"),
                ("next_tab", "ctrl+tab"),
                ("previous_tab", "ctrl+shift+tab"),
                ("back", "alt+left"),
                ("forward", "alt+right"),
                ("reload", "ctrl+r"),
            ];
        }
        "sldworks" => {
            let mut commands = vec![
                ("zoom_to_fit", "f"),
                ("front_view", "ctrl+1"),
                ("back_view", "ctrl+2"),
                ("left_view", "ctrl+3"),
                ("right_view", "ctrl+4"),
                ("top_view", "ctrl+5"),
                ("bottom_view", "ctrl+6"),
                ("isometric_view", "ctrl+7"),
                ("normal_to", "ctrl+8"),
            ];
            if file_requested {
                commands.push(("save", "ctrl+s"));
            }
            return commands;
        }
        "acrord32" | "acrobat" => {
            let mut commands = vec![
                ("find", "ctrl+f"),
                ("advanced_search", "ctrl+shift+f"),
                ("go_to_page", "ctrl+shift+n"),
                ("fit_page", "ctrl+0"),
                ("actual_size", "ctrl+1"),
                ("fit_width", "ctrl+2"),
                ("previous_page", "pageup"),
                ("next_page", "pagedown"),
            ];
            if file_requested {
                commands.extend([("save", "ctrl+s"), ("save_as_dialog", "ctrl+shift+s")]);
            }
            return commands;
        }
        _ => return out,
    };
    out.extend_from_slice(specific);
    out.push(("undo", "ctrl+z"));
    if !matches!(app, "illustrator" | "photoshop") {
        out.push(("redo", "ctrl+y"));
    }
    if matches!(
        app,
        "winword" | "excel" | "powerpnt" | "notepad" | "code" | "cursor"
    ) {
        out.extend([("find", "ctrl+f"), ("replace_dialog", "ctrl+h")]);
    }
    if matches!(app, "winword" | "excel" | "powerpnt") {
        out.extend([
            ("bold", "ctrl+b"),
            ("italic", "ctrl+i"),
            ("underline", "ctrl+u"),
        ]);
    }
    if matches!(app, "winword" | "powerpnt") {
        out.extend([
            ("align_left", "ctrl+l"),
            ("align_right", "ctrl+r"),
            ("center", "ctrl+e"),
        ]);
    }
    if file_requested {
        out.push(("save", "ctrl+s"));
        out.push((
            "save_as_dialog",
            match app {
                "winword" | "excel" | "powerpnt" | "mspaint" | "paintapp" => "f12",
                _ => "ctrl+shift+s",
            },
        ));
    }
    out
}

fn available(w: WindowTarget, file: bool) -> Vec<Command> {
    platform::exe_name(w.pid as u32)
        .map(|exe| commands(&exe, file))
        .unwrap_or_default()
}

pub(super) fn expose(tools: &mut Value, w: WindowTarget, file: bool) {
    let names: Vec<_> = available(w, file).into_iter().map(|c| c.0).collect();
    if names.is_empty() {
        return;
    }
    if let Some(list) = tools.as_array_mut() {
        list.push(json!({"type":"function","function":{"name":"app_command",
            "description":"在当前应用对焦点或选区执行一个命令。先确认焦点，优先用文档工具精确编辑。发送后重新 observe 核实结果并处理对话框。仅按用户明确要求保存或另存。",
            "parameters":{"type":"object","properties":{"snapshot_id":{"type":"integer"},"command":{"type":"string","enum":names}},"required":["command","snapshot_id"],"additionalProperties":false}}}));
    }
}

pub(super) fn keys(w: WindowTarget, file: bool, args: &Value) -> Result<Value, String> {
    let (_, combo) = available(w, file)
        .into_iter()
        .find(|c| args["command"] == c.0)
        .ok_or("当前应用或任务不支持此命令")?;
    let mut keys: Vec<_> = combo.split('+').collect();
    let key = keys.pop().ok_or("缺少按键")?;
    Ok(json!({"mode":"foreground","key":key,"modifiers":keys,"snapshot_id":args["snapshot_id"]}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn commands_are_scoped_and_save_is_conditional() {
        assert!(commands("unknown.exe", true).is_empty());
        for app in [
            "illustrator",
            "photoshop",
            "winword",
            "excel",
            "powerpnt",
            "notepad",
            "code",
            "cursor",
            "mspaint",
            "paintapp",
            "explorer",
            "chrome",
            "msedge",
            "sldworks",
            "acrord32",
            "acrobat",
        ] {
            let basic = commands(app, false);
            assert!(!basic.is_empty());
            assert!(!basic.iter().any(|(name, combo)| name.starts_with("save")
                || matches!(*combo, "ctrl+s" | "ctrl+shift+s" | "f12")));
            let full = commands(app, true);
            for (i, (name, combo)) in full.iter().enumerate() {
                assert!(!full[..i].iter().any(|c| c.0 == *name));
                let mut parts = combo.rsplit('+');
                assert!(!parts.next().unwrap().is_empty());
                assert!(parts.all(|v| matches!(v, "ctrl" | "alt" | "shift")));
            }
        }
        assert!(commands("Illustrator.EXE", true).contains(&("save", "ctrl+s")));
        assert!(!commands("excel", true).contains(&("make_clip", "ctrl+7")));
    }
}
