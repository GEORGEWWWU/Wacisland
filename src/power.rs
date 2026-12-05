//! Native Windows power / battery event monitor (zero polling threads, zero extra crates).
//! Uses `GetSystemPowerStatus` triggered by `WM_POWERBROADCAST` (`PBT_APMPOWERSTATUSCHANGE`).

pub const WM_POWERBROADCAST: u32 = 0x0218;
pub const PBT_APMPOWERSTATUSCHANGE: usize = 0x000A;
pub const WM_APP_POWER_PREVIEW: u32 = 0x8000 + 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerBannerKind {
    Charging,
    Unplugged,
    LowBattery,
}

impl PowerBannerKind {
    pub fn to_wparam(self) -> usize {
        match self {
            Self::Charging => 1,
            Self::Unplugged => 2,
            Self::LowBattery => 3,
        }
    }

    pub fn from_wparam(w: usize) -> Option<Self> {
        match w {
            1 => Some(Self::Charging),
            2 => Some(Self::Unplugged),
            3 => Some(Self::LowBattery),
            _ => None,
        }
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Charging => "正在充电",
            Self::Unplugged => "已断开电源",
            Self::LowBattery => "电量不足",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PowerBanner {
    pub kind: PowerBannerKind,
    pub percent: u8,
}

impl PowerBanner {
    pub fn duration_ms(self) -> u64 {
        match self.kind {
            PowerBannerKind::LowBattery => 3600,
            PowerBannerKind::Charging | PowerBannerKind::Unplugged => 2800,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct SystemPowerStatus {
    ac_line_status: u8,
    battery_flag: u8,
    battery_life_percent: u8,
    system_status_flag: u8,
    battery_life_time: u32,
    battery_full_life_time: u32,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetSystemPowerStatus(lp_system_power_status: *mut SystemPowerStatus) -> i32;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawPowerSample {
    pub has_battery: bool,
    pub ac_online: Option<bool>,
    pub percent: Option<u8>,
}

fn read_system_power() -> Option<RawPowerSample> {
    let mut s = SystemPowerStatus::default();
    let ok = unsafe { GetSystemPowerStatus(&mut s) };
    if ok == 0 {
        return None;
    }
    let has_battery = s.battery_flag != 255 && (s.battery_flag & 128) == 0;
    let ac_online = match s.ac_line_status {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    };
    let percent = (s.battery_life_percent <= 100).then_some(s.battery_life_percent);
    Some(RawPowerSample {
        has_battery,
        ac_online,
        percent,
    })
}

pub struct PowerMonitor {
    last_ac_online: Option<bool>,
    /// 0 = normal, 1 = alerted <=20%, 2 = alerted <=10%
    low_alert_tier: u8,
}

impl PowerMonitor {
    pub fn new() -> Self {
        let mut mon = Self {
            last_ac_online: None,
            low_alert_tier: 0,
        };
        if let Some(sample) = read_system_power() {
            mon.seed(sample);
        }
        mon
    }

    fn seed(&mut self, sample: RawPowerSample) {
        if !sample.has_battery {
            return;
        }
        self.last_ac_online = sample.ac_online;
        if sample.ac_online == Some(false) {
            if let Some(pct) = sample.percent {
                self.low_alert_tier = if pct <= 10 {
                    2
                } else if pct <= 20 {
                    1
                } else {
                    0
                };
            }
        }
    }

    pub fn on_power_broadcast(&mut self) -> Option<PowerBanner> {
        let sample = read_system_power()?;
        self.process_sample(sample)
    }

    pub fn process_sample(&mut self, sample: RawPowerSample) -> Option<PowerBanner> {
        if !sample.has_battery {
            return None;
        }
        let ac = sample.ac_online?;
        let pct = sample.percent.unwrap_or(0).min(100);

        if let Some(prev_ac) = self.last_ac_online {
            if ac != prev_ac {
                self.last_ac_online = Some(ac);
                if ac {
                    self.low_alert_tier = 0;
                    return Some(PowerBanner {
                        kind: PowerBannerKind::Charging,
                        percent: pct,
                    });
                } else {
                    if pct > 20 {
                        self.low_alert_tier = 0;
                    }
                    return Some(PowerBanner {
                        kind: PowerBannerKind::Unplugged,
                        percent: pct,
                    });
                }
            }
        } else {
            self.last_ac_online = Some(ac);
            return None;
        }

        if ac {
            if pct >= 25 {
                self.low_alert_tier = 0;
            }
            return None;
        }

        if pct >= 25 {
            self.low_alert_tier = 0;
            return None;
        }
        if pct <= 10 && self.low_alert_tier < 2 {
            self.low_alert_tier = 2;
            return Some(PowerBanner {
                kind: PowerBannerKind::LowBattery,
                percent: pct,
            });
        }
        if pct <= 20 && self.low_alert_tier < 1 {
            self.low_alert_tier = 1;
            return Some(PowerBanner {
                kind: PowerBannerKind::LowBattery,
                percent: pct,
            });
        }
        None
    }
}

/// Parses `--preview-power <charging|unplugged|low> [percent]` from CLI args.
pub fn parse_preview_args<I, S>(args: I) -> Option<PowerBanner>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        if arg.as_ref().eq_ignore_ascii_case("--preview-power") {
            let mode = iter.next()?;
            let (kind, default_pct) = match mode.as_ref().to_ascii_lowercase().as_str() {
                "charging" | "charge" | "ac" => (PowerBannerKind::Charging, 82),
                "unplugged" | "unplug" | "battery" => (PowerBannerKind::Unplugged, 68),
                "low" | "lowbattery" | "low-battery" => (PowerBannerKind::LowBattery, 15),
                _ => return None,
            };
            let percent = iter
                .next()
                .and_then(|s| s.as_ref().parse::<u8>().ok())
                .unwrap_or(default_pct)
                .min(100);
            return Some(PowerBanner { kind, percent });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_charge_unplug_and_low_battery_tiers_without_spam() {
        let mut mon = PowerMonitor {
            last_ac_online: None,
            low_alert_tier: 0,
        };
        mon.seed(RawPowerSample {
            has_battery: true,
            ac_online: Some(false),
            percent: Some(60),
        });

        // Plug in -> Charging
        assert_eq!(
            mon.process_sample(RawPowerSample {
                has_battery: true,
                ac_online: Some(true),
                percent: Some(61),
            }),
            Some(PowerBanner {
                kind: PowerBannerKind::Charging,
                percent: 61,
            })
        );
        // Same state while charging -> no duplicate
        assert_eq!(
            mon.process_sample(RawPowerSample {
                has_battery: true,
                ac_online: Some(true),
                percent: Some(62),
            }),
            None
        );
        // Unplug -> Unplugged
        assert_eq!(
            mon.process_sample(RawPowerSample {
                has_battery: true,
                ac_online: Some(false),
                percent: Some(62),
            }),
            Some(PowerBanner {
                kind: PowerBannerKind::Unplugged,
                percent: 62,
            })
        );
        // Drop to 20% -> LowBattery (tier 1)
        assert_eq!(
            mon.process_sample(RawPowerSample {
                has_battery: true,
                ac_online: Some(false),
                percent: Some(20),
            }),
            Some(PowerBanner {
                kind: PowerBannerKind::LowBattery,
                percent: 20,
            })
        );
        // Drop to 18% -> no spam
        assert_eq!(
            mon.process_sample(RawPowerSample {
                has_battery: true,
                ac_online: Some(false),
                percent: Some(18),
            }),
            None
        );
        // Drop to 10% -> LowBattery (tier 2)
        assert_eq!(
            mon.process_sample(RawPowerSample {
                has_battery: true,
                ac_online: Some(false),
                percent: Some(10),
            }),
            Some(PowerBanner {
                kind: PowerBannerKind::LowBattery,
                percent: 10,
            })
        );
        // Desktop without battery -> ignored
        assert_eq!(
            mon.process_sample(RawPowerSample {
                has_battery: false,
                ac_online: Some(true),
                percent: None,
            }),
            None
        );
    }

    #[test]
    fn parses_preview_cli_args() {
        assert_eq!(
            parse_preview_args(["Wacisland.exe", "--preview-power", "charging", "85"]),
            Some(PowerBanner {
                kind: PowerBannerKind::Charging,
                percent: 85,
            })
        );
        assert_eq!(
            parse_preview_args(["Wacisland.exe", "--preview-power", "unplugged"]),
            Some(PowerBanner {
                kind: PowerBannerKind::Unplugged,
                percent: 68,
            })
        );
        assert_eq!(
            parse_preview_args(["Wacisland.exe", "--preview-power", "low", "12"]),
            Some(PowerBanner {
                kind: PowerBannerKind::LowBattery,
                percent: 12,
            })
        );
        assert_eq!(parse_preview_args(["Wacisland.exe"]), None);
    }
}
