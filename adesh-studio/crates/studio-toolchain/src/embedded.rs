use std::path::{Path, PathBuf};
use std::process::Command;
use studio_core::{
    StudioError, StudioResult,
    contracts::{FlashRequest, FlashResult, FlasherInfo, SerialPortInfo},
};

const KNOWN_FLASHERS: &[(&str, &str)] = &[
    ("probe-rs", "ARM Cortex-M / RISC-V flashing & RTT debug"),
    ("openocd", "On-chip JTAG/SWD debugger & flash programmer"),
    ("esptool", "ESP32 / ESP8266 serial bootloader flasher"),
    ("avrdude", "AVR / Arduino Uno / Mega / Nano flasher"),
    ("arduino-cli", "Arduino board manager, compile & upload CLI"),
    ("dfu-util", "USB DFU bootloader flasher (STM32 / RP2040)"),
    ("picotool", "Raspberry Pi RP2040 / RP2350 UF2/BOOTSEL tool"),
    ("bossac", "SAM / Arduino Due / Zero serial flasher"),
    ("stm32flash", "STM32 UART bootloader flasher"),
];

fn find_on_path(name: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    let candidates: Vec<String> = if cfg!(windows) {
        vec![format!("{name}.exe"), format!("{name}.cmd"), format!("{name}.bat"), name.to_string()]
    } else {
        vec![name.to_string()]
    };
    for dir in std::env::split_paths(&paths) {
        for candidate in &candidates {
            let full = dir.join(candidate);
            if full.is_file() {
                return Some(full);
            }
        }
    }
    None
}

/// Discover installed flashing / debugging CLI tools on the user's PATH.
pub fn discover_flashers() -> Vec<FlasherInfo> {
    KNOWN_FLASHERS
        .iter()
        .map(|(name, purpose)| {
            let found = find_on_path(name);
            FlasherInfo {
                name: (*name).to_string(),
                path: found.as_ref().map(|p| p.display().to_string()),
                available: found.is_some(),
                purpose: (*purpose).to_string(),
            }
        })
        .collect()
}

/// Enumerate serial/COM ports available on the host OS without extra native crates.
pub fn detect_serial_ports() -> Vec<SerialPortInfo> {
    #[cfg(windows)]
    {
        detect_windows_ports()
    }
    #[cfg(target_os = "macos")]
    {
        detect_unix_ports(&["cu.usb", "cu.SLAB", "cu.wchusb", "cu.Bluetooth-Incoming-Port"])
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        detect_unix_ports(&["ttyUSB", "ttyACM", "ttyAMA", "rfcomm"])
    }
}

#[cfg(windows)]
fn detect_windows_ports() -> Vec<SerialPortInfo> {
    // Prefer PnP serial metadata via PowerShell; fall back cleanly to SerialPort::GetPortNames().
    let script = r#"
$ErrorActionPreference='SilentlyContinue'
$out = @()
$pnp = Get-CimInstance Win32_PnPEntity -Filter "Name LIKE '%(COM%'"
foreach ($dev in $pnp) {
  if ($dev.Name -match '\((COM\d+)\)') {
    $port = $matches[1]
    $vid = $null; $pid = $null
    if ($dev.DeviceID -match 'VID_([0-9A-Fa-f]{4})') { $vid = $matches[1].ToUpper() }
    if ($dev.DeviceID -match 'PID_([0-9A-Fa-f]{4})') { $pid = $matches[1].ToUpper() }
    $out += [pscustomobject]@{
      port = $port
      description = $dev.Name
      vid = $vid
      pid = $pid
      manufacturer = $dev.Manufacturer
      transport = if ($dev.DeviceID -like 'USB*') { 'USB' } elseif ($dev.DeviceID -like 'BTHENUM*') { 'Bluetooth' } else { 'Serial' }
    }
  }
}
if ($out.Count -eq 0) {
  foreach ($name in [System.IO.Ports.SerialPort]::GetPortNames()) {
    $out += [pscustomobject]@{ port = $name; description = $name; vid = $null; pid = $null; manufacturer = $null; transport = 'Serial' }
  }
}
$out | Sort-Object port -Unique | ConvertTo-Json -Compress
"#;
    let output = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output();
    let Ok(output) = output else { return Vec::new(); };
    if !output.status.success() { return Vec::new(); }
    let raw = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if raw.is_empty() || raw == "null" { return Vec::new(); }
    if let Ok(list) = serde_json::from_str::<Vec<SerialPortInfo>>(&raw) {
        return list;
    }
    if let Ok(single) = serde_json::from_str::<SerialPortInfo>(&raw) {
        return vec![single];
    }
    Vec::new()
}

#[cfg(unix)]
fn detect_unix_ports(prefixes: &[&str]) -> Vec<SerialPortInfo> {
    let mut ports = Vec::new();
    let Ok(entries) = std::fs::read_dir("/dev") else { return ports; };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if prefixes.iter().any(|prefix| name.starts_with(prefix)) {
            let full = format!("/dev/{name}");
            let transport = if name.to_ascii_lowercase().contains("usb") || name.starts_with("ttyACM") || name.contains("SLAB") || name.contains("wch") {
                "USB"
            } else if name.to_ascii_lowercase().contains("bluetooth") || name.starts_with("rfcomm") {
                "Bluetooth"
            } else {
                "Serial"
            };
            ports.push(SerialPortInfo {
                port: full.clone(),
                description: format!("{name} ({transport})"),
                vid: None,
                pid: None,
                manufacturer: None,
                transport: transport.to_string(),
            });
        }
    }
    ports.sort_by(|a, b| a.port.cmp(&b.port));
    ports
}

/// Build the argv list for flashing a firmware artifact with the selected tool.
pub fn build_flash_args(req: &FlashRequest, resolved_firmware: &Path) -> StudioResult<(String, Vec<String>)> {
    let fw = resolved_firmware.display().to_string();
    let port = req.port.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let baud = if req.baud == 0 { 115_200 } else { req.baud }.to_string();

    let (bin, args) = match req.tool.as_str() {
        "probe-rs" => (
            "probe-rs",
            vec!["download".into(), "--chip".into(), req.board_id.clone(), fw],
        ),
        "esptool" => {
            let p = port.ok_or_else(|| StudioError::new("invalid_request", "Select a serial port before flashing with esptool."))?;
            (
                "esptool",
                vec![
                    "--port".into(), p.into(),
                    "--baud".into(), baud,
                    "write_flash".into(), "0x0".into(), fw,
                ],
            )
        }
        "avrdude" => {
            let p = port.ok_or_else(|| StudioError::new("invalid_request", "Select a serial port before flashing with avrdude."))?;
            (
                "avrdude",
                vec![
                    "-p".into(), "atmega328p".into(),
                    "-c".into(), "arduino".into(),
                    "-P".into(), p.into(),
                    "-b".into(), baud,
                    "-U".into(), format!("flash:w:{fw}:i"),
                ],
            )
        }
        "arduino-cli" => {
            let p = port.ok_or_else(|| StudioError::new("invalid_request", "Select a serial port before uploading with arduino-cli."))?;
            (
                "arduino-cli",
                vec!["upload".into(), "-p".into(), p.into(), "--fqbn".into(), req.board_id.clone(), "--input-file".into(), fw],
            )
        }
        "dfu-util" => (
            "dfu-util",
            vec!["-a".into(), "0".into(), "-s".into(), "0x08000000:leave".into(), "-D".into(), fw],
        ),
        "picotool" => (
            "picotool",
            vec!["load".into(), "-f".into(), fw],
        ),
        "stm32flash" => {
            let p = port.ok_or_else(|| StudioError::new("invalid_request", "Select a serial port before flashing with stm32flash."))?;
            ("stm32flash", vec!["-w".into(), fw, "-b".into(), baud, p.into()])
        }
        "openocd" => (
            "openocd",
            vec!["-c".into(), format!("program \"{fw}\" verify reset exit")],
        ),
        other => {
            return Err(StudioError::new("invalid_request", format!("Unsupported flasher tool: {other}")));
        }
    };
    Ok((bin.to_string(), args))
}

/// Execute (or dry-run preview) a firmware flash command safely inside a trusted workspace.
pub fn execute_flash(workspace_root: &Path, req: &FlashRequest) -> StudioResult<FlashResult> {
    let fw_rel = req.firmware_path.trim();
    if fw_rel.is_empty() {
        return Err(StudioError::new("invalid_request", "Specify a firmware artifact path (e.g. build/firmware.elf or .bin/.hex)."));
    }
    let resolved = if Path::new(fw_rel).is_absolute() {
        PathBuf::from(fw_rel)
    } else {
        workspace_root.join(fw_rel)
    };
    let (tool_name, args) = build_flash_args(req, &resolved)?;
    let display_cmd = format!("{tool_name} {}", args.join(" "));

    if req.dry_run {
        return Ok(FlashResult {
            command: display_cmd,
            exit_code: Some(0),
            output: "[dry-run] Command prepared. No hardware was written.\n".to_string(),
            executed: false,
        });
    }

    if !resolved.is_file() {
        return Err(StudioError::new(
            "not_found",
            format!("Firmware file not found: {}. Build or verify your artifact first.", resolved.display()),
        ));
    }

    let Some(tool_path) = find_on_path(&tool_name) else {
        return Err(StudioError::new(
            "tool_not_found",
            format!("`{tool_name}` is not installed or not on PATH. Install it and refresh the Embedded toolchain view."),
        ));
    };

    let output = Command::new(tool_path)
        .args(&args)
        .current_dir(workspace_root)
        .output()
        .map_err(|e| StudioError::new("process_error", format!("Failed to start {tool_name}: {e}")))?;

    let mut combined = String::new();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stdout.is_empty() { combined.push_str(&stdout); }
    if !stderr.is_empty() {
        if !combined.is_empty() && !combined.ends_with('\n') { combined.push('\n'); }
        combined.push_str(&stderr);
    }
    Ok(FlashResult {
        command: display_cmd,
        exit_code: output.status.code(),
        output: combined,
        executed: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_dry_run_command_for_esptool_and_probe_rs() {
        let req = FlashRequest {
            tool: "esptool".into(),
            port: Some("COM4".into()),
            board_id: "esp32".into(),
            firmware_path: "build/app.bin".into(),
            baud: 921_600,
            dry_run: true,
        };
        let (bin, args) = build_flash_args(&req, Path::new("build/app.bin")).unwrap();
        assert_eq!(bin, "esptool");
        assert!(args.contains(&"COM4".to_string()));
        assert!(args.contains(&"921600".to_string()));

        let res = execute_flash(Path::new("."), &req).unwrap();
        assert!(!res.executed);
        assert!(res.command.starts_with("esptool"));

        let missing_port = FlashRequest { port: None, ..req };
        assert!(build_flash_args(&missing_port, Path::new("build/app.bin")).is_err());

        let probe_req = FlashRequest {
            tool: "probe-rs".into(),
            port: None,
            board_id: "STM32F407VGTx".into(),
            firmware_path: "target/fw.elf".into(),
            baud: 115_200,
            dry_run: true,
        };
        let (bin2, args2) = build_flash_args(&probe_req, Path::new("target/fw.elf")).unwrap();
        assert_eq!(bin2, "probe-rs");
        assert_eq!(args2[0], "download");
    }

    #[test]
    fn discover_flashers_returns_known_tools() {
        let tools = discover_flashers();
        assert!(tools.iter().any(|t| t.name == "probe-rs"));
        assert!(tools.iter().any(|t| t.name == "esptool"));
        assert!(tools.iter().any(|t| t.name == "avrdude"));
    }
}
