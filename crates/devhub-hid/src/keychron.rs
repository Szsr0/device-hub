//! Keychron M7 (1K) configuration over numbered HID feature reports.
//! Packet layouts and connection handling are documented in docs/KEYCHRON_M7.md.

use crate::transport::Channel;
use devhub_core::*;
use std::collections::BTreeMap;
use std::ffi::CString;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

const SHORT: u8 = 0x51;
const LONG: u8 = 0x52;
const MAX_DPI: u32 = 26_000;
const DPI_STEP: u32 = 100;
const STAGES: usize = 5;
const RATES: [i64; 3] = [125, 500, 1_000];
const RATE_TABLE: [u8; 6] = [125, 0, 244, 1, 232, 3];
const SENSOR_TOGGLES: [(&str, &str, u8); 4] = [
    ("ripple", "リップル制御", 0x04),
    ("angle_snap", "直線補正", 0x08),
    ("motion_sync", "モーション同期", 0x10),
    ("reverse_scroll", "スクロール方向を反転", 0x40),
];
const BUTTONS: [(u8, &str, MouseFn); 7] = [
    (0, "左クリック", MouseFn::Left),
    (2, "右クリック", MouseFn::Right),
    (1, "ホイールクリック", MouseFn::Middle),
    (3, "サイド (進む)", MouseFn::Forward),
    (4, "サイド (戻る)", MouseFn::Back),
    (14, "ホイール上", MouseFn::ScrollUp),
    (13, "ホイール下", MouseFn::ScrollDown),
];
const EXTRA_BUTTON: u8 = 7;
const MOUSE_FUNCTIONS: [(MouseFn, [u8; 3]); 10] = [
    (MouseFn::Left, [1, 0, 0]),
    (MouseFn::Right, [2, 0, 0]),
    (MouseFn::Middle, [4, 0, 0]),
    (MouseFn::Forward, [8, 0, 0]),
    (MouseFn::Back, [16, 0, 0]),
    (MouseFn::DoubleClick, [128, 0, 0]),
    (MouseFn::ScrollUp, [0, 2, 0]),
    (MouseFn::ScrollDown, [0, 254, 0]),
    (MouseFn::ScrollLeft, [0, 0, 254]),
    (MouseFn::ScrollRight, [0, 0, 2]),
];
const MEDIA_FUNCTIONS: [(MediaFn, u8); 6] = [
    (MediaFn::VolumeUp, 0xe9),
    (MediaFn::VolumeDown, 0xea),
    (MediaFn::Mute, 0xe2),
    (MediaFn::PlayPause, 0xcd),
    (MediaFn::Prev, 0xb6),
    (MediaFn::Next, 0xb5),
];
const DPI_FUNCTIONS: [(DpiFn, u8); 3] = [(DpiFn::Cycle, 1), (DpiFn::Up, 2), (DpiFn::Down, 3)];

pub(crate) struct KeychronDriver {
    io: Mutex<Option<Connection>>,
    path: CString,
    info: DeviceInfo,
}

pub(crate) fn open(
    device: hidapi::HidDevice,
    path: CString,
    mut info: DeviceInfo,
) -> HubResult<KeychronDriver> {
    let io = Connection {
        channel: Channel::open(device, 65, 65),
        wireless: info.transport == Transport::Wireless24G,
    };
    let base = io.check_link()?;
    info.battery = Some(battery(&base));
    info.firmware = io.read(SHORT, &[0x04, 0], None).ok().and_then(firmware);
    if io.wireless {
        info.dongle_firmware = io.read(SHORT, &[0x04, 0xaa], None).ok().and_then(firmware);
    }
    Ok(KeychronDriver {
        io: Mutex::new(Some(io)),
        path,
        info,
    })
}

impl KeychronDriver {
    fn with_connection<T>(&self, operation: impl Fn(&Connection) -> HubResult<T>) -> HubResult<T> {
        let mut io = self.io.lock().unwrap_or_else(|p| p.into_inner());
        with_reconnect(&mut io, || self.reopen(), operation)
    }

    fn reopen(&self) -> HubResult<Connection> {
        let device = crate::transport::open()?
            .open_path(&self.path)
            .map_err(|e| HubError::Io(format!("Keychron M7 HID reopen: {e}")))?;
        let io = Connection {
            channel: Channel::open(device, 65, 65),
            wireless: self.info.transport == Transport::Wireless24G,
        };
        if io.wireless {
            io.check_link()?;
        }
        Ok(io)
    }
}

/// A reset can invalidate the HID handle while leaving the Windows device path
/// unchanged. Each M7 write first reads the current value, so replaying an
/// operation after a transport failure also checks whether it already applied.
fn with_reconnect<C, T>(
    connection: &mut Option<C>,
    reopen: impl Fn() -> HubResult<C>,
    operation: impl Fn(&C) -> HubResult<T>,
) -> HubResult<T> {
    let current = match connection {
        Some(current) => current,
        None => connection.insert(reopen()?),
    };
    let result = operation(current);
    if !matches!(&result, Err(HubError::Io(_) | HubError::Disconnected)) {
        return result;
    }

    // Release the old handle before opening the same interface again.
    drop(connection.take());
    let current = reopen()?;
    let result = operation(&current);
    if !matches!(&result, Err(HubError::Io(_) | HubError::Disconnected)) {
        *connection = Some(current);
    }
    result
}

fn protocol_error(message: &str) -> HubError {
    HubError::Protocol(format!("Keychron M7: {message}"))
}

struct Connection {
    channel: Channel,
    wireless: bool,
}

impl Connection {
    fn slot(&self) -> usize {
        usize::from(self.wireless)
    }

    fn check_link(&self) -> HubResult<[u8; 65]> {
        if self.wireless {
            let receiver = self.read(SHORT, &[0x03], None)?;
            if receiver[3..7] != [0x34, 0x34, 0x44, 0xd0] {
                return Err(HubError::Unsupported("M7 1K 以外の Keychron ペアリング"));
            }
        }
        let base = self.read(SHORT, &[0x06], None)?;
        if self.wireless && base[10] & 0x08 == 0 {
            return Err(protocol_error("マウスを動かすか、2.4 GHz 接続を確認してください"));
        }
        Ok(base)
    }

    fn drain_input(&self) {
        for _ in 0..8 {
            if self.channel.recv(1).is_err() {
                break;
            }
        }
    }

    fn wait_ack(&self, status: u8) -> HubResult<()> {
        let deadline = Instant::now() + Duration::from_millis(1500);
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            let reply = self.channel.recv(left.as_millis().max(1) as i32)?;
            if reply.starts_with(&[0x54, 0xe4, status]) {
                return Ok(());
            }
        }
        Err(protocol_error("レシーバーからの応答がありません"))
    }

    fn read(&self, report: u8, body: &[u8], index: Option<u8>) -> HubResult<[u8; 65]> {
        let relayed = self.wireless && report == LONG;
        if relayed {
            self.drain_input();
        }
        self.channel.send_numbered_feature(report, body)?;
        if relayed {
            self.wait_ack(1)?;
        }
        for _ in 0..6 {
            thread::sleep(Duration::from_millis(15));
            let reply = self.channel.get_numbered_feature(report)?;
            if reply[0] == report && reply[1] == body[0] && index.is_none_or(|i| reply[2] == i) {
                return Ok(reply);
            }
        }
        Err(protocol_error("要求と一致する Feature Report がありません"))
    }

    fn write(&self, report: u8, body: &[u8]) -> HubResult<()> {
        if self.wireless {
            self.check_link()?;
            self.drain_input();
        }
        self.channel.send_numbered_feature(report, body)?;
        if self.wireless {
            self.wait_ack(0)?;
        }
        Ok(())
    }

    fn verify(&self, read_matches: impl Fn() -> HubResult<bool>) -> HubResult<()> {
        for _ in 0..4 {
            thread::sleep(Duration::from_millis(35));
            if read_matches()? {
                return Ok(());
            }
        }
        Err(protocol_error("書き込み後の読み戻しが設定値と一致しません"))
    }

    fn profile(&self) -> HubResult<Profile> {
        Profile::parse(self.read(LONG, &[0x67], None)?, self.slot())
    }

    fn rates(&self) -> HubResult<[u8; 3]> {
        let data = self.read(SHORT, &[0x07], None)?;
        Ok([data[3], data[4], data[5]].map(|v| (v >> 4) & 7))
    }

    fn button(&self, index: u8, kind: u8) -> HubResult<ButtonAction> {
        match kind {
            0 => Ok(default_button(index)),
            4 => Ok(ButtonAction::Unsupported { ty: kind, params: vec![] }),
            _ => {
                let reply = self.read(LONG, &[0x62, index], Some(index))?;
                if reply[4] != kind {
                    return Err(protocol_error("ボタン設定の種類が読み取り中に変わりました"));
                }
                Ok(decode_button(index, kind, &reply[5..11]))
            }
        }
    }

    fn button_types(&self) -> HubResult<[u8; 65]> {
        self.read(LONG, &[0x61], None)
    }

    fn set_dpi(&self, current: &Profile, stages: &[DpiStage], active: usize) -> HubResult<()> {
        let values = dpi_values(stages, active)?;
        if current.count == stages.len()
            && current.values[..current.count] == values[..stages.len()]
            && current.active[self.slot()] == active as u8
        {
            return Ok(());
        }
        let mut levels = current.active.map(|v| v.min(stages.len() as u8 - 1));
        levels[self.slot()] = active as u8;
        let mut ladder = current.values;
        ladder[..stages.len()].copy_from_slice(&values[..stages.len()]);
        self.write(SHORT, &dpi_command(levels, ladder, stages.len()))?;
        self.verify(|| {
            let actual = self.profile()?;
            Ok(actual.count == stages.len()
                && actual.values[..actual.count] == values[..stages.len()]
                && actual.active[self.slot()] == active as u8)
        })
    }

    fn set_setting(&self, id: &str, value: &SettingValue) -> HubResult<()> {
        match (id, value) {
            ("polling_rate", SettingValue::Choice(hz)) => {
                let index = RATES.iter().position(|rate| rate == hz)
                    .ok_or_else(|| HubError::Invalid("ポーリングレート".into()))? as u8;
                let mut rates = self.rates()?;
                if rates[self.slot()] == index {
                    return Ok(());
                }
                rates[self.slot()] = index;
                let mut command = [0x41, rates[0], rates[1], rates[2], 0, 0, 0, 0, 0, 0];
                command[4..].copy_from_slice(&RATE_TABLE);
                self.write(SHORT, &command)?;
                self.verify(|| Ok(self.rates()?[self.slot()] == index))
            }
            ("debounce", SettingValue::Num(ms))
                if ms.is_finite() && (0.0..=20.0).contains(ms) && ms.fract() == 0.0 =>
            {
                let ms = *ms as u8;
                if self.profile()?.debounce == ms {
                    return Ok(());
                }
                self.write(SHORT, &[0x43, ms])?;
                self.verify(|| Ok(self.profile()?.debounce == ms))
            }
            ("lod", SettingValue::Choice(mm)) if [10, 20].contains(mm) => {
                self.set_sensor(1, *mm == 10)
            }
            (id, SettingValue::Bool(enabled)) => {
                let mask = SENSOR_TOGGLES.iter().find(|(name, _, _)| id == *name)
                    .map(|(_, _, mask)| *mask).ok_or(HubError::Unsupported("setting"))?;
                self.set_sensor(mask, *enabled)
            }
            _ => Err(HubError::Invalid(format!("M7 の設定値 {id}"))),
        }
    }

    fn set_sensor(&self, mask: u8, enabled: bool) -> HubResult<()> {
        let current = self.profile()?.sensor;
        if (current & mask != 0) == enabled {
            return Ok(());
        }
        let next = if enabled { current | mask } else { current & !mask };
        self.write(SHORT, &sensor_command(next))?;
        self.verify(|| Ok((self.profile()?.sensor & mask != 0) == enabled))
    }

    fn set_button(&self, slot: usize, action: &ButtonAction) -> HubResult<()> {
        let index = button_slots().nth(slot).map(|(index, _)| index)
            .ok_or_else(|| HubError::Invalid("ボタン番号".into()))?;
        let types = self.button_types()?;
        let current = self.button(index, types[2 + index as usize])?;
        if &current == action {
            return Ok(());
        }
        let left = ButtonAction::Mouse(MouseFn::Left);
        if current == left && action != &left {
            let mut has_other_left = false;
            for (other, _) in button_slots().filter(|(other, _)| *other != index) {
                if self.button(other, types[2 + other as usize])? == left {
                    has_other_left = true;
                    break;
                }
            }
            if !has_other_left {
                return Err(HubError::Invalid("左クリックを少なくとも1個残してください".into()));
            }
        }
        let mut command = [0; 13];
        command[..3].copy_from_slice(&[0x52, index, 0]);
        command[3..].copy_from_slice(&encode_button(index, action)?);
        self.write(LONG, &command)?;
        self.verify(|| {
            let types = self.button_types()?;
            Ok(&self.button(index, types[2 + index as usize])? == action)
        })
    }
}

struct Profile {
    number: u8,
    active: [u8; 3],
    values: [u16; STAGES],
    count: usize,
    sensor: u8,
    debounce: u8,
}

impl Profile {
    fn parse(report: [u8; 65], slot: usize) -> HubResult<Self> {
        let count = match report[16] {
            0 => STAGES,
            n if n as usize <= STAGES => n as usize,
            _ => return Err(protocol_error("DPI ステージ数が範囲外です")),
        };
        let active = [report[3], report[4], report[5]].map(|v| v & 0x0f);
        let values = std::array::from_fn(|i| u16::from_le_bytes([report[6 + 2 * i], report[7 + 2 * i]]));
        if active[slot] as usize >= count
            || values[..count].iter().any(|&v| !(DPI_STEP..=MAX_DPI).contains(&(v as u32)))
        {
            return Err(protocol_error("DPI 応答の値が範囲外です"));
        }
        Ok(Self { number: report[2], active, values, count, sensor: report[17], debounce: report[18] })
    }

    fn stages(&self) -> Vec<DpiStage> {
        self.values[..self.count].iter().map(|&x| DpiStage {
            x: x.into(), y: None, color: Rgb::default(), enabled: true,
        }).collect()
    }
}

fn dpi_values(stages: &[DpiStage], active: usize) -> HubResult<[u16; STAGES]> {
    if !(1..=STAGES).contains(&stages.len()) || active >= stages.len() {
        return Err(HubError::Invalid("DPI ステージ数または現在のステージ".into()));
    }
    let mut values = [0; STAGES];
    for (index, stage) in stages.iter().enumerate() {
        let x = stage.x;
        if !stage.enabled || stage.y.is_some_and(|y| y != x)
            || !(DPI_STEP..=MAX_DPI).contains(&x)
        {
            return Err(HubError::Invalid("DPI ステージの値".into()));
        }
        values[index] = x as u16;
    }
    Ok(values)
}

fn dpi_command(active: [u8; 3], values: [u16; STAGES], count: usize) -> [u8; 15] {
    let mut body = [0; 15];
    body[..4].copy_from_slice(&[0x40, active[0], active[1], active[2]]);
    for (bytes, value) in body[4..14].chunks_exact_mut(2).zip(values) {
        bytes.copy_from_slice(&value.to_le_bytes());
    }
    body[14] = count as u8;
    body
}

fn sensor_command(flags: u8) -> [u8; 7] {
    let flag = |mask| if flags & mask == 0 { 2 } else { 1 };
    [0x42, flag(1), flag(4), flag(8), flag(16), 0, if flags & 0x40 == 0 { 1 } else { 2 }]
}

fn battery(report: &[u8; 65]) -> Battery {
    Battery {
        percent: (report[11] <= 100).then_some(report[11]),
        charging: report[12] != 0,
    }
}

fn firmware(report: [u8; 65]) -> Option<String> {
    let length = usize::from(report[2]).min(18);
    let version: String = report[3..3 + length].iter()
        .filter(|c| c.is_ascii_graphic()).map(|&c| char::from(c)).collect();
    (!version.is_empty()).then_some(version)
}

fn button_slots() -> impl Iterator<Item = (u8, &'static str)> {
    BUTTONS.iter().map(|&(index, name, _)| (index, name))
        .chain([(EXTRA_BUTTON, "サイド (マクロボタン)")])
}

fn default_button(index: u8) -> ButtonAction {
    BUTTONS.iter().find(|&&(key, _, _)| key == index)
        .map(|&(_, _, function)| ButtonAction::Mouse(function))
        .unwrap_or(ButtonAction::Key(KeyStroke { mods: 0, usage: 0x41 }))
}

fn decode_button(index: u8, kind: u8, data: &[u8]) -> ButtonAction {
    let zero_after = |n| data[n..].iter().all(|&byte| byte == 0);
    let decoded = match kind {
        0 => Some(default_button(index)),
        1 if zero_after(3) => MOUSE_FUNCTIONS.iter().find(|(_, wire)| wire == &data[..3])
            .map(|&(function, _)| ButtonAction::Mouse(function)),
        2 if zero_after(2) => Some(ButtonAction::Key(KeyStroke { mods: data[0], usage: data[1].into() })),
        3 if zero_after(1) => MEDIA_FUNCTIONS.iter().find(|(_, wire)| *wire == data[0])
            .map(|&(function, _)| ButtonAction::Media(function)),
        5 if zero_after(1) => DPI_FUNCTIONS.iter().find(|(_, wire)| *wire == data[0])
            .map(|&(function, _)| ButtonAction::Dpi(function)),
        9 if zero_after(0) => Some(ButtonAction::Disabled),
        _ => None,
    };
    decoded.unwrap_or_else(|| ButtonAction::Unsupported { ty: kind, params: data.to_vec() })
}

fn encode_button(index: u8, action: &ButtonAction) -> HubResult<[u8; 10]> {
    let mut data = [0; 10];
    if action == &default_button(index) {
        return Ok(data);
    }
    match *action {
        ButtonAction::Mouse(function) => {
            let (_, wire) = MOUSE_FUNCTIONS.iter().find(|(mouse, _)| *mouse == function)
                .ok_or(HubError::Unsupported("mouse action"))?;
            data[0] = 1;
            data[1..4].copy_from_slice(wire);
        }
        ButtonAction::Key(KeyStroke { mods, usage }) if (1..=255).contains(&usage) => {
            data[..3].copy_from_slice(&[2, mods, usage as u8]);
        }
        ButtonAction::Media(function) => {
            let (_, wire) = MEDIA_FUNCTIONS.iter().find(|(media, _)| *media == function)
                .ok_or(HubError::Unsupported("media action"))?;
            data[..2].copy_from_slice(&[3, *wire]);
        }
        ButtonAction::Dpi(function) => {
            let (_, wire) = DPI_FUNCTIONS.iter().find(|(dpi, _)| *dpi == function)
                .ok_or(HubError::Unsupported("DPI action"))?;
            data[..2].copy_from_slice(&[5, *wire]);
        }
        ButtonAction::Disabled => data[0] = 9,
        _ => return Err(HubError::Unsupported("button action")),
    }
    Ok(data)
}

impl DeviceDriver for KeychronDriver {
    fn info(&self) -> DeviceInfo {
        self.info.clone()
    }

    fn caps(&self) -> Capabilities {
        use section::*;
        let mut caps = Capabilities::empty();
        caps.battery = true;
        caps.mouse = Some(MouseCaps {
            dpi_min: DPI_STEP, dpi_max: MAX_DPI, dpi_step: DPI_STEP,
            min_stages: 1, max_stages: STAGES,
            xy_split: false, stage_colors: false, stage_toggle: false,
            buttons: button_slots().map(|(_, name)| ButtonSlot { name: name.into() }).collect(),
            button_kinds: vec![
                ButtonActionKind::Mouse, ButtonActionKind::Key, ButtonActionKind::Media,
                ButtonActionKind::Dpi, ButtonActionKind::Disabled,
            ],
            require_left_click: true, macros: None, live_buttons: vec![], adaptive_dpi: None,
        });
        caps.settings = vec![
            SettingSpec::choice("polling_rate", PERFORMANCE, "ポーリングレート",
                RATES.into_iter().map(|hz| ChoiceOpt::new(hz, format!("{hz} Hz"))).collect()),
            SettingSpec::choice("lod", SENSOR, "リフトオフ距離",
                vec![ChoiceOpt::new(10, "1.0 mm"), ChoiceOpt::new(20, "2.0 mm")]),
            SettingSpec::slider("debounce", CLICK, "クリックデバウンス", 0., 20., 1., "ms"),
        ];
        caps.settings.extend(SENSOR_TOGGLES.iter().map(|(id, label, _)| SettingSpec::toggle(id, SENSOR, label)));
        caps
    }

    fn read(&self) -> HubResult<DeviceState> {
        self.with_connection(|io| {
            if io.wireless {
                io.check_link()?;
            }
            let profile = io.profile()?;
            let mut settings = BTreeMap::new();
            let rates = io.rates()?;
            if let Some(&rate) = RATES.get(rates[io.slot()] as usize) {
                settings.insert("polling_rate".into(), SettingValue::Choice(rate));
            }
            settings.insert("debounce".into(), SettingValue::Num(profile.debounce.into()));
            settings.insert("lod".into(), SettingValue::Choice(if profile.sensor & 1 == 0 { 20 } else { 10 }));
            for (id, _, mask) in SENSOR_TOGGLES {
                settings.insert(id.into(), SettingValue::Bool(profile.sensor & mask != 0));
            }
            let types = io.button_types()?;
            let buttons = button_slots().map(|(index, _)| io.button(index, types[2 + index as usize]))
                .collect::<HubResult<Vec<_>>>()?;
            Ok(DeviceState {
                profile: ProfileState { active: profile.number, names: vec![] },
                settings,
                mouse: Some(MouseState {
                    stages: profile.stages(), active_stage: profile.active[io.slot()].into(),
                    buttons, macros: vec![], adaptive: None,
                }),
                keyboard: None,
                lighting: BTreeMap::new(),
                peq: None,
            })
        })
    }

    fn apply(&self, change: &Change) -> HubResult<()> {
        self.with_connection(|io| match change {
            Change::DpiStages { stages, active } => io.set_dpi(&io.profile()?, stages, *active),
            Change::ActiveStage(active) => {
                let profile = io.profile()?;
                io.set_dpi(&profile, &profile.stages(), *active)
            }
            Change::Setting { id, value } => io.set_setting(id, value),
            Change::Button { slot, action } => io.set_button(*slot, action),
            _ => Err(HubError::Unsupported("Keychron M7")),
        })
    }

    fn battery(&self) -> HubResult<Battery> {
        self.with_connection(|io| Ok(battery(&io.check_link()?)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn reopens_a_stale_handle_and_retries_once() {
        let mut connection = Some(1);
        let attempts = Cell::new(0);
        let result = with_reconnect(&mut connection, || Ok(2), |handle| {
            attempts.set(attempts.get() + 1);
            if *handle == 1 {
                Err(HubError::Disconnected)
            } else {
                Ok(*handle)
            }
        });
        assert_eq!(result.unwrap(), 2);
        assert_eq!(connection, Some(2));
        assert_eq!(attempts.get(), 2);
    }

    #[test]
    fn failed_retry_discards_handle_but_protocol_errors_keep_it() {
        let mut connection = Some(1);
        let error = with_reconnect(&mut connection, || Ok(2), |_| {
            Err::<(), _>(HubError::Io("device handle lost".into()))
        });
        assert!(matches!(error, Err(HubError::Io(_))));
        assert_eq!(connection, None);

        let error = with_reconnect(&mut connection, || Ok(3), |_| {
            Err::<(), _>(HubError::Protocol("unexpected reply".into()))
        });
        assert!(matches!(error, Err(HubError::Protocol(_))));
        assert_eq!(connection, Some(3));
    }

    #[test]
    fn classic_profile_and_dpi_frame() {
        let mut bytes = [0; 65];
        bytes[..19].copy_from_slice(&[
            0x52, 0x67, 0, 0x21, 0x24, 0x10, 0x90, 1, 0x20, 3, 0x40, 6,
            0x80, 12, 0x88, 19, 5, 0x35, 8,
        ]);
        let profile = Profile::parse(bytes, 0).unwrap();
        assert_eq!(profile.active, [1, 4, 0]);
        assert_eq!(profile.values, [400, 800, 1600, 3200, 5000]);
        assert_eq!(profile.debounce, 8);
        assert_eq!(sensor_command(profile.sensor), [0x42, 1, 1, 2, 1, 0, 1]);
        assert_eq!(
            dpi_command([2, 4, 0], profile.values, 5),
            [0x40, 2, 4, 0, 0x90, 1, 0x20, 3, 0x40, 6, 0x80, 12, 0x88, 19, 5]
        );
        bytes[16] = 6;
        assert!(Profile::parse(bytes, 0).is_err());
    }

    #[test]
    fn button_codec_preserves_unknown_bindings() {
        let action = ButtonAction::Key(KeyStroke { mods: 2, usage: 4 });
        let encoded = encode_button(EXTRA_BUTTON, &action).unwrap();
        assert_eq!(&encoded[..3], &[2, 2, 4]);
        assert_eq!(decode_button(EXTRA_BUTTON, encoded[0], &encoded[1..7]), action);
        let unknown = decode_button(EXTRA_BUTTON, 2, &[2, 4, 5, 0, 0, 0]);
        assert!(matches!(unknown, ButtonAction::Unsupported { .. }));
        assert!(encode_button(EXTRA_BUTTON, &unknown).is_err());
        assert_eq!(encode_button(0, &ButtonAction::Mouse(MouseFn::Left)).unwrap(), [0; 10]);
    }
}
