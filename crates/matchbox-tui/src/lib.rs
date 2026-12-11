use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use matchbox_vm::types::{BxNativeFunction, BxVM, BxValue};
use matchbox_vm::{BxObject, bx_methods};

pub mod canvas;
pub mod color;
pub mod imaging;
pub mod rendering_context;
mod terminal;
mod widget;

#[cfg(test)]
mod tui_app_test;

pub use terminal::TUI;
pub use widget::{
    BlockWidget, BorderType, ButtonWidget, HBoxWidget, InputWidget, ListStyle, ListWidget,
    ProgressBarWidget, TableColumn, TableWidget, TextAlignment, TextWidget, VBoxWidget, WidgetKind,
    WidgetRegistry,
};

#[derive(Debug, BxObject)]
pub struct TUIApp {
    pub quit: bool,
}

#[bx_methods]
impl TUIApp {
    pub fn bx_run(&mut self, vm: &mut dyn BxVM) -> Result<(), String> {
        self.run(vm)
    }

    pub fn bx_is_quit(&self) -> bool {
        self.quit
    }

    pub fn bx_stop(&mut self) {
        self.quit = true;
    }
}

impl TUIApp {
    pub fn run(&mut self, vm: &mut dyn BxVM) -> Result<(), String> {
        TUI::with_current(|tui| tui.init())?;

        while !self.quit {
            // 1. Poll for events
            let event_res = TUI::with_current(|tui| tui.bx_poll_event(vm, 10.0));
            if let Ok(event_val) = event_res {
                if !event_val.is_null() {
                    if let Some(event_id) = event_val.as_gc_id() {
                        let event_type = vm.to_string(vm.struct_get(event_id, "type"));

                        if event_type == "key" {
                            let key = vm.to_string(vm.struct_get(event_id, "key"));
                            if key == "Ctrl+c" {
                                self.quit = true;
                            }
                        } else if event_type == "click" {
                            let widget_id_val = vm.struct_get(event_id, "widgetId");
                            if !widget_id_val.is_null() {
                                let widget_id = widget_id_val.as_number() as usize;
                                if let Some(WidgetKind::Button(button)) =
                                    WidgetRegistry::get(widget_id)
                                {
                                    if let Some(callback) = button.on_click {
                                        // Spawn a fiber for the click handler
                                        if let Some(chunk) = vm.current_chunk() {
                                            let _ = vm.spawn_by_value(&callback, vec![], 0, chunk);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // 2. Check dirty and render
            let is_dirty = TUI::with_current(|tui| tui.is_dirty());
            if is_dirty {
                TUI::with_current(|tui| {
                    tui.begin_frame();
                    let _ = tui.end_frame(vm);
                    tui.set_dirty_val(false);
                });
            }

            // 3. Yield to other fibers
            vm.yield_fiber();
        }

        TUI::with_current(|tui| tui.shutdown())?;
        Ok(())
    }

    pub fn stop(&mut self) {
        self.quit = true;
    }
}

pub fn create_tui_app(_vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let app = TUIApp { quit: false };
    Ok(BxValue::new_ptr(
        matchbox_vm::types::BxVM::native_object_new(_vm, Rc::new(RefCell::new(app))),
    ))
}

pub fn create_tui(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let tui = TUI::new();
    let id = vm.native_object_new(Rc::new(RefCell::new(tui)));
    Ok(BxValue::new_ptr(id))
}

pub fn create_text_widget(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let widget = TextWidget {
        text: String::new(),
        alignment: TextAlignment::Left,
        wrap: false,
        fg_color: None,
        bold: false,
        italic: false,
        underline: false,
        z_index: 0,
    };
    let id = vm.native_object_new(Rc::new(RefCell::new(widget)));
    Ok(BxValue::new_ptr(id))
}

pub fn create_list_widget(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let widget = ListWidget {
        items: Vec::new(),
        selected: 0,
        style: ListStyle::Plain,
        highlight_symbol: None,
        z_index: 0,
    };
    let id = vm.native_object_new(Rc::new(RefCell::new(widget)));
    Ok(BxValue::new_ptr(id))
}

pub fn create_table_widget(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let widget = TableWidget {
        columns: Vec::new(),
        rows: Vec::new(),
        selected: 0,
        show_header: true,
        column_widths: None,
    };
    let id = vm.native_object_new(Rc::new(RefCell::new(widget)));
    Ok(BxValue::new_ptr(id))
}

pub fn create_block_widget(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let widget = BlockWidget {
        title: String::new(),
        border_type: BorderType::Plain,
        inner_widget: None,
        z_index: 0,
    };
    let id = vm.native_object_new(Rc::new(RefCell::new(widget)));
    Ok(BxValue::new_ptr(id))
}

pub fn create_input_widget(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let widget = InputWidget {
        value: String::new(),
        placeholder: String::new(),
        prompt: String::new(),
        z_index: 0,
    };
    let id = vm.native_object_new(Rc::new(RefCell::new(widget)));
    Ok(BxValue::new_ptr(id))
}

pub fn create_custom_widget(_vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("Custom widget requires an object".to_string());
    }
    let widget = WidgetKind::Custom(args[0]);
    let id = WidgetRegistry::insert(widget);
    Ok(BxValue::new_number(id as f64))
}

pub fn create_vbox_widget(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let widget = crate::widget::VBoxWidget {
        children: Vec::new(),
        z_index: 0,
    };
    let id = vm.native_object_new(Rc::new(RefCell::new(widget)));
    Ok(BxValue::new_ptr(id))
}

pub fn create_hbox_widget(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let widget = crate::widget::HBoxWidget {
        children: Vec::new(),
        z_index: 0,
    };
    let id = vm.native_object_new(Rc::new(RefCell::new(widget)));
    Ok(BxValue::new_ptr(id))
}

pub fn create_button_widget(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let widget = crate::widget::ButtonWidget {
        label: String::new(),
        on_click: None,
        z_index: 0,
    };
    let id = vm.native_object_new(Rc::new(RefCell::new(widget)));
    Ok(BxValue::new_ptr(id))
}

pub fn create_progress_bar_widget(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let widget = ProgressBarWidget {
        completed: 0,
        total: 0,
        start_color: None,
        end_color: None,
        empty_color: None,
        show_label: true,
        label_position: "center".to_string(),
        fill_char: None,
        empty_char: None,
        z_index: 0,
    };
    let id = vm.native_object_new(Rc::new(RefCell::new(widget)));
    Ok(BxValue::new_ptr(id))
}

/// `imageDecode( source, maxWidth, maxHeight )`: `source` is a file path or binary data (PNG or JPEG). Returns
/// `{ width, height, rows }` where `rows` is an array of `height` arrays of `width` integers `0xRRGGBB` (alpha composited over
/// black), reduced with a box filter to fit `maxWidth` x `maxHeight` pixels and never enlarged. Throws for an unreadable or
/// unsupported picture.
pub fn image_decode_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 3 {
        return Err(format!("imageDecode requires 3 arguments (source, maxWidth, maxHeight), got {}", args.len()));
    }
    let data = if vm.is_bytes(args[0]) {
        vm.to_bytes(args[0])?
    } else {
        let path = vm.to_string(args[0]);
        std::fs::read(&path).map_err(|e| format!("imageDecode: cannot read [{path}]: {e}"))?
    };
    let dim = |v: BxValue| v.as_number().clamp(0.0, 1e9) as u32;
    let decoded = imaging::decode_rows(&data, dim(args[1]), dim(args[2]))?;
    let rows = vm.array_new();
    for row in &decoded.rows {
        let r = vm.array_new();
        for px in row {
            vm.array_push(r, BxValue::new_int(*px as i32));
        }
        vm.array_push(rows, BxValue::new_ptr(r));
    }
    let out = vm.struct_new();
    vm.struct_set(out, "width", BxValue::new_int(decoded.width as i32));
    vm.struct_set(out, "height", BxValue::new_int(decoded.height as i32));
    vm.struct_set(out, "rows", BxValue::new_ptr(rows));
    Ok(BxValue::new_ptr(out))
}

/// The functions the crate adds to the VM (`imageDecode`), next to `register_classes()`.
pub fn register_bifs() -> HashMap<String, BxNativeFunction> {
    let mut map = HashMap::new();
    map.insert("imageDecode".to_string(), image_decode_bif as BxNativeFunction);
    map
}

pub fn register_classes() -> HashMap<String, BxNativeFunction> {
    let mut map = HashMap::new();
    map.insert("tui.App".to_string(), create_tui_app as BxNativeFunction);
    map.insert("tui.TUI".to_string(), create_tui as BxNativeFunction);
    map.insert(
        "tui.Text".to_string(),
        create_text_widget as BxNativeFunction,
    );
    map.insert(
        "tui.List".to_string(),
        create_list_widget as BxNativeFunction,
    );
    map.insert(
        "tui.Table".to_string(),
        create_table_widget as BxNativeFunction,
    );
    map.insert(
        "tui.Block".to_string(),
        create_block_widget as BxNativeFunction,
    );
    map.insert(
        "tui.Input".to_string(),
        create_input_widget as BxNativeFunction,
    );
    map.insert(
        "tui.Custom".to_string(),
        create_custom_widget as BxNativeFunction,
    );
    map.insert(
        "tui.VBox".to_string(),
        create_vbox_widget as BxNativeFunction,
    );
    map.insert(
        "tui.HBox".to_string(),
        create_hbox_widget as BxNativeFunction,
    );
    map.insert(
        "tui.Button".to_string(),
        create_button_widget as BxNativeFunction,
    );
    map.insert(
        "tui.ProgressBar".to_string(),
        create_progress_bar_widget as BxNativeFunction,
    );
    map
}

#[cfg(test)]
mod bif_tests {
    use super::*;
    /// A 2 x 4 PNG: red, green / blue, white / black, yellow / cyan, magenta.
    const FOUR_ROWS: &[u8] = &[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x04, 0x08, 0x02, 0x00, 0x00, 0x00, 0x2b, 0x8d, 0x79, 0x6e, 0x00, 0x00, 0x00, 0x17, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xc0, 0x00, 0xc2, 0x0c, 0xff, 0x81, 0x00, 0x42, 0x43, 0x38, 0x0c, 0xff, 0x01, 0x93, 0x88, 0x0b, 0xf5, 0x0c, 0xe8, 0x91, 0x3d, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82];

    fn vm() -> matchbox_vm::vm::VM {
        matchbox_vm::vm::VM::new_with_bifs(register_bifs(), register_classes())
    }

    fn rows_of(vm: &mut matchbox_vm::vm::VM, result: BxValue) -> (i32, i32, Vec<Vec<i32>>) {
        let id = result.as_gc_id().unwrap();
        let int = |v: BxValue| v.as_number() as i32;
        let (w, h) = (int(vm.struct_get(id, "width")), int(vm.struct_get(id, "height")));
        let rows = vm.struct_get(id, "rows").as_gc_id().unwrap();
        let mut out = Vec::new();
        for y in 0..vm.array_len(rows) {
            let row = vm.array_get(rows, y).as_gc_id().unwrap();
            out.push((0..vm.array_len(row)).map(|x| int(vm.array_get(row, x))).collect());
        }
        (w, h, out)
    }

    #[test]
    fn image_decode_takes_a_path_or_binary_and_returns_rgb_rows() {
        let mut vm = vm();
        let path = std::env::temp_dir().join(format!("matchbox-imagedecode-{}.png", std::process::id()));
        std::fs::write(&path, FOUR_ROWS).unwrap();
        let src = BxValue::new_ptr(vm.string_new(path.to_string_lossy().to_string()));
        let r = image_decode_bif(&mut vm, &[src, BxValue::new_int(100), BxValue::new_int(100)]).unwrap();
        let (w, h, rows) = rows_of(&mut vm, r);
        assert_eq!((w, h), (2, 4));
        assert_eq!(rows[0], vec![0xFF0000, 0x00FF00]);
        assert_eq!(rows[1], vec![0x0000FF, 0xFFFFFF]);
        let bytes = BxValue::new_ptr(vm.bytes_new(FOUR_ROWS.to_vec()));
        let r = image_decode_bif(&mut vm, &[bytes, BxValue::new_int(1), BxValue::new_int(2)]).unwrap();
        let (w, h, rows) = rows_of(&mut vm, r);
        assert_eq!((w, h), (1, 2));
        assert_eq!(rows.len(), 2);
        let missing = BxValue::new_ptr(vm.string_new("/nonexistent/x.png".to_string()));
        assert!(image_decode_bif(&mut vm, &[missing, BxValue::new_int(4), BxValue::new_int(4)]).is_err());
        let junk = BxValue::new_ptr(vm.bytes_new(b"hello".to_vec()));
        assert!(image_decode_bif(&mut vm, &[junk, BxValue::new_int(4), BxValue::new_int(4)]).is_err());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn raw_is_queued_until_a_frame_ends_and_capabilities_has_both_flags() {
        let mut vm = vm();
        let mut tui = TUI::new();
        tui.bx_raw("\u{1b}Pq#0;2;0;0;0\u{1b}\\".to_string());
        tui.bx_raw("tail".to_string());
        let pending = tui.bx_raw_pending(&mut vm);
        assert_eq!(vm.to_string(pending), "\u{1b}Pq#0;2;0;0;0\u{1b}\\tail");
        let caps = tui.bx_capabilities(&mut vm).as_gc_id().unwrap();
        assert!(vm.struct_key_exists(caps, "kitty") && vm.struct_key_exists(caps, "sixel"));
    }
}
