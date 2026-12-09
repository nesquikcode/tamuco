use super::*;

#[derive(Default)]
struct Echo;

impl PluginImpl for Echo {
    fn manifest(&self) -> Manifest {
        Manifest {
            id: 1,
            name: "echo".to_string(),
            api: ABI_VERSION,
            required: false,
            capabilities: vec!["ui.settings".to_string()],
        }
    }

    fn on_startup(&mut self) -> Vec<Command> {
        vec![Command::Notify {
            text: "started".to_string(),
        }]
    }

    fn settings_sections(&self) -> Vec<SettingsSection> {
        vec![SettingsSection {
            title: "Echo".to_string(),
            rows: vec![SettingsRow::Text("hello".to_string())],
        }]
    }

    fn on_server_event(&mut self, event: &ServerEvent) -> Vec<Command> {
        vec![Command::Notify {
            text: format!("echo {} bytes", event.payload.len()),
        }]
    }
}

#[derive(Default)]
struct PanicPlugin;

impl PluginImpl for PanicPlugin {
    fn manifest(&self) -> Manifest {
        Manifest {
            id: 2,
            name: "panic".to_string(),
            api: ABI_VERSION,
            required: false,
            capabilities: Vec::new(),
        }
    }

    fn on_startup(&mut self) -> Vec<Command> {
        panic!("boom");
    }
}

fn create(table: &PluginVTable) -> Handle {
    // SAFETY: `create` is the constructor stored in this vtable.
    let handle = unsafe { (table.create)() };
    assert!(!handle.is_null());
    handle
}

fn destroy(table: &PluginVTable, handle: Handle) {
    // SAFETY: the handle was created by the matching vtable.
    unsafe { (table.destroy)(handle) };
}

#[test]
fn version_and_size_mismatches_are_rejected() {
    let mut table = vtable_for::<Echo>();
    // SAFETY: the local table is a valid vtable.
    assert!(unsafe { validate_vtable(&table) }.is_ok());

    table.abi_version = ABI_VERSION + 1;
    assert!(matches!(
        unsafe { validate_vtable(&table) },
        Err(AbiError::AbiMismatch { .. })
    ));

    table.abi_version = ABI_VERSION;
    table.size = 1;
    assert!(matches!(
        unsafe { validate_vtable(&table) },
        Err(AbiError::VtableTooSmall { .. })
    ));
}

#[test]
fn unknown_operation_returns_an_error_instead_of_panicking() {
    let table = vtable_for::<Echo>();
    let handle = create(&table);

    let result = unsafe { invoke::<(), Manifest>(&table, handle, 999, &()) };
    assert_eq!(result, Err(AbiError::Status(error::UNKNOWN_OP)));

    destroy(&table, handle);
}

#[test]
fn buffer_length_is_negotiated_before_writing() {
    let table = vtable_for::<Echo>();
    let handle = create(&table);

    // Probe with no output buffer.
    // SAFETY: empty input has no bytes and the handle is live.
    let needed = unsafe { (table.call)(handle, op::STARTUP, ptr::null(), 0, ptr::null_mut(), 0) };
    assert!(needed > 1, "startup answer must need a real buffer");

    // A too-small buffer reports the same length and writes nothing.
    let mut small = [0u8; 1];
    // SAFETY: the buffer has the advertised capacity.
    let again = unsafe {
        (table.call)(
            handle,
            op::STARTUP,
            ptr::null(),
            0,
            small.as_mut_ptr(),
            small.len(),
        )
    };
    assert_eq!(again, needed);
    assert_eq!(small, [0u8]);

    // The full buffer receives the postcard blob.
    let mut full = vec![0u8; needed as usize];
    // SAFETY: the buffer has exactly the requested length.
    let written = unsafe {
        (table.call)(
            handle,
            op::STARTUP,
            ptr::null(),
            0,
            full.as_mut_ptr(),
            full.len(),
        )
    };
    assert_eq!(written, needed);
    let commands: Vec<Command> = postcard::from_bytes(&full).unwrap();
    assert_eq!(
        commands,
        vec![Command::Notify {
            text: "started".to_string()
        }]
    );

    // The high-level helper follows the same protocol.
    let via_helper = unsafe { invoke::<(), Vec<Command>>(&table, handle, op::STARTUP, &()) };
    assert_eq!(via_helper.unwrap(), commands);

    destroy(&table, handle);
}

#[test]
fn requests_and_answers_roundtrip_through_the_shim() {
    let table = vtable_for::<Echo>();
    let handle = create(&table);

    let manifest = unsafe { invoke::<(), Manifest>(&table, handle, op::MANIFEST, &()) }.unwrap();
    assert_eq!(manifest.name, "echo");
    assert_eq!(manifest.id, 1);

    let sections =
        unsafe { invoke::<(), Vec<SettingsSection>>(&table, handle, op::SETTINGS, &()) }.unwrap();
    assert_eq!(sections.len(), 1);
    assert_eq!(sections[0].title, "Echo");

    let event = ServerEvent {
        server_index: 3,
        plugin_id: 1,
        payload: vec![1, 2, 3],
    };
    let commands =
        unsafe { invoke::<ServerEvent, Vec<Command>>(&table, handle, op::SERVER_EVENT, &event) }
            .unwrap();
    assert_eq!(
        commands,
        vec![Command::Notify {
            text: "echo 3 bytes".to_string()
        }]
    );

    destroy(&table, handle);
}

#[test]
fn panic_is_caught_at_the_shim_boundary() {
    let table = vtable_for::<PanicPlugin>();
    let handle = create(&table);

    let result = unsafe { invoke::<(), Vec<Command>>(&table, handle, op::STARTUP, &()) };
    assert_eq!(result, Err(AbiError::Status(error::PANIC)));

    destroy(&table, handle);
}

#[test]
fn unknown_capability_is_rejected_by_manifest_validation() {
    let manifest = Manifest {
        id: 3,
        name: "bad".to_string(),
        api: ABI_VERSION,
        required: false,
        capabilities: vec!["does.not.exist".to_string()],
    };
    assert!(matches!(
        manifest.validate(ABI_VERSION, &["messages.read", "ui.settings"]),
        Err(ManifestError::UnknownCapability(name)) if name == "does.not.exist"
    ));
}
