//! Bounded CMOS RTC reader used by the desktop menu bar.
use crate::{
    port::{inb, outb},
    sync::IrqLock,
};

const CMOS_INDEX: u16 = 0x70;
const CMOS_DATA: u16 = 0x71;
const SECONDS: u8 = 0x00;
const MINUTES: u8 = 0x02;
const HOURS: u8 = 0x04;
const STATUS_A: u8 = 0x0A;
const STATUS_B: u8 = 0x0B;
const UPDATE_IN_PROGRESS: u8 = 1 << 7;
const BINARY_MODE: u8 = 1 << 2;
const TWENTY_FOUR_HOUR_MODE: u8 = 1 << 1;
const PM_FLAG: u8 = 1 << 7;

static CMOS_LOCK: IrqLock<()> = IrqLock::new(());

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct RtcTime {
    pub hours: u8,
    pub minutes: u8,
    pub seconds: u8,
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct RawTime {
    seconds: u8,
    minutes: u8,
    hours: u8,
    status_b: u8,
}

pub fn read_time() -> Option<RtcTime> {
    CMOS_LOCK.with(|_| {
        for _ in 0..8 {
            if read_register(STATUS_A) & UPDATE_IN_PROGRESS != 0 {
                continue;
            }
            let first = read_raw_time();
            let second = read_raw_time();
            if first == second {
                return decode(first);
            }
        }
        None
    })
}

fn read_raw_time() -> RawTime {
    RawTime {
        seconds: read_register(SECONDS),
        minutes: read_register(MINUTES),
        hours: read_register(HOURS),
        status_b: read_register(STATUS_B),
    }
}

fn read_register(register: u8) -> u8 {
    // SAFETY: access is serialized by CMOS_LOCK and limited to the RTC index/data ports.
    unsafe {
        outb(CMOS_INDEX, register & 0x7F);
        inb(CMOS_DATA)
    }
}

fn decode(raw: RawTime) -> Option<RtcTime> {
    let binary_mode = raw.status_b & BINARY_MODE != 0;
    let seconds = decode_number(raw.seconds, binary_mode)?;
    let minutes = decode_number(raw.minutes, binary_mode)?;
    let mut hours = decode_number(raw.hours & !PM_FLAG, binary_mode)?;

    if raw.status_b & TWENTY_FOUR_HOUR_MODE == 0 {
        if !(1..=12).contains(&hours) {
            return None;
        }
        hours %= 12;
        if raw.hours & PM_FLAG != 0 {
            hours += 12;
        }
    }
    if seconds >= 60 || minutes >= 60 || hours >= 24 {
        return None;
    }
    Some(RtcTime {
        hours,
        minutes,
        seconds,
    })
}

fn decode_number(value: u8, binary_mode: bool) -> Option<u8> {
    let decoded = if binary_mode {
        value
    } else {
        let low = value & 0x0F;
        let high = value >> 4;
        if low > 9 || high > 9 {
            return None;
        }
        high.checked_mul(10)?.checked_add(low)?
    };
    Some(decoded)
}
