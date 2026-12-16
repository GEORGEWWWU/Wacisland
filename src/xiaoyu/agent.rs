use super::expression::Expression;
use crate::{
    config::AppConfig,
    smtc::MediaSnapshot,
    weather::{WeatherData, WeatherIcon},
    widgets::WidgetSnapshot,
};
use std::time::{Duration, Instant};

pub struct AgentContext<'a> {
    pub now: Instant,
    pub day: u32,
    pub hour: u16,
    pub minute: u16,
    pub config: &'a AppConfig,
    pub widgets: &'a WidgetSnapshot,
    pub media: &'a MediaSnapshot,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    Ambient,
    Asked,
}
pub struct Reply {
    pub text: String,
    pub expression: Expression,
}
pub trait DecisionProvider {
    fn decide(&mut self, context: &AgentContext<'_>, trigger: Trigger) -> Option<Reply>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Topic {
    Downpour,
    Storm,
    Rain,
    SoonRain,
    Snow,
    Fog,
    Wind,
    Cold,
    Heat,
    Dry,
    Swing,
    Night,
    Morning,
    Lunch,
    Afternoon,
    Evening,
    Pleasant,
    Weather,
    Cpu,
    Ram,
    Network,
    Media,
    Missing,
}
const COUNT: usize = 23;
pub struct OfflineAgent {
    spoken: [Option<Instant>; COUNT],
    last: Option<Instant>,
    day: u32,
    greeted: u8,
    variant: u32,
}
impl Default for OfflineAgent {
    fn default() -> Self {
        Self {
            spoken: [None; COUNT],
            last: None,
            day: 0,
            greeted: 0,
            variant: 0,
        }
    }
}
impl AgentContext<'_> {
    fn weather(&self) -> Option<&WeatherData> {
        let w = &self.widgets.weather;
        (self.config.weather_widget_enabled
            && w.valid
            && !w.needs_key
            && w.fetched_at.is_some_and(|t| {
                self.now.saturating_duration_since(t) <= Duration::from_secs(3600)
            })
            && w.temp_c.is_finite()
            && w.feels_like_c.is_finite()
            && (-100.0..65.0).contains(&w.temp_c)
            && (-120.0..90.0).contains(&w.feels_like_c))
        .then_some(w)
    }
}
impl OfflineAgent {
    fn available(&self, topic: Topic, c: &AgentContext<'_>, trigger: Trigger) -> bool {
        let interval = if trigger == Trigger::Asked { 60 } else { 7200 };
        self.spoken[topic as usize]
            .is_none_or(|t| c.now.saturating_duration_since(t) >= Duration::from_secs(interval))
    }
    fn reply(&mut self, topic: Topic, c: &AgentContext<'_>) -> Reply {
        self.spoken[topic as usize] = Some(c.now);
        self.last = Some(c.now);
        self.variant = self.variant.wrapping_add(1);
        let w = c.weather();
        let city = w
            .map(|w| {
                w.city
                    .chars()
                    .filter(|ch| !ch.is_control())
                    .take(8)
                    .collect::<String>()
            })
            .unwrap_or_default();
        let text = if crate::i18n::is_english() {
            let pfx = if city.is_empty() { String::new() } else { format!("{city}: ") };
            match topic {
                Topic::Downpour => format!("{pfx}Heavy rain — stay safe out there!"),
                Topic::Storm => format!("{pfx}Stormy outside — be careful!"),
                Topic::Rain => format!("{pfx}Raining now — grab an umbrella!"),
                Topic::SoonRain => format!("{pfx}Rain soon — pack an umbrella!"),
                Topic::Snow => format!("{pfx}Snowy out — bundle up!"),
                Topic::Fog => format!("{pfx}Foggy out — watch your step!"),
                Topic::Wind => format!("{pfx}Pretty windy outside today!"),
                Topic::Cold => format!("{pfx}Chilly out — wear a layer!"),
                Topic::Heat => format!("{pfx}Hot out — stay cool & hydrate!"),
                Topic::Dry => format!("{pfx}Dry air today — drink some water!"),
                Topic::Swing => format!("{pfx}Big temp swing — bring a jacket!"),
                Topic::Pleasant => format!("{pfx}Lovely weather out right now!"),
                Topic::Weather => {
                    let w = w.unwrap();
                    let cond = crate::i18n::tr(&w.condition);
                    format!("{pfx}{cond}, {:.0}°C right now", w.temp_c)
                }
                Topic::Night => "Getting late — don't forget to sleep!".into(),
                Topic::Morning => if self.variant % 2 == 0 {
                    "Morning! Ready for a fresh start?"
                } else {
                    "Good morning! Grab some breakfast~"
                }.into(),
                Topic::Lunch => "Lunchtime! Take a real break~".into(),
                Topic::Afternoon => "Afternoon! Rest your eyes for a sec~".into(),
                Topic::Evening => "Evening! Time to wind down~".into(),
                Topic::Cpu => format!("CPU's at {:.0}% — I'll wait with you~", c.widgets.cpu_percent),
                Topic::Ram => format!("RAM's at {:.0}% — maybe close a few tabs?", c.widgets.ram_percent),
                Topic::Network => "Network's busy — hanging out with you~".into(),
                Topic::Media => format!("Liked \"{}\"? Play it again?", c.media.title.chars().take(16).collect::<String>()),
                Topic::Missing => "Weather's not ready yet — check back soon!".into(),
            }
        } else {
            match topic {
                Topic::Downpour => format!("{city}有暴雨，出门注意安全呀~"),
                Topic::Storm => format!("{city}有雷雨，出门要注意安全呀~"),
                Topic::Rain => format!("{city}正在下雨，带上伞再出门呀~"),
                Topic::SoonRain => format!("{city}接下来可能有雨，记得带伞呀~"),
                Topic::Snow => format!("{city}有雪，穿暖一点，走路慢一点~"),
                Topic::Fog => format!("{city}有雾，出行留意能见度呀~"),
                Topic::Wind => format!("{city}风有些大，出门留意身边呀~"),
                Topic::Cold => format!("{city}体感有点冷，多穿一件再出门呀~"),
                Topic::Heat => format!("{city}体感有点热，找阴凉处歇歇、喝点水呀~"),
                Topic::Dry => format!("{city}空气有些干，记得喝水和保湿呀~"),
                Topic::Swing => format!("{city}今天温差有点大，带件薄外套吧~"),
                Topic::Pleasant => format!("{city}这会儿挺舒适，有空看看窗外呀~"),
                Topic::Weather => {
                    let w = w.unwrap();
                    format!(
                        "{city}现在{}，约{:.0}度哦~",
                        w.condition.chars().take(7).collect::<String>(),
                        w.temp_c
                    )
                }
                Topic::Night => "夜深啦，事情慢慢做，也给自己留点睡眠呀~".into(),
                Topic::Morning => if self.variant % 2 == 0 {
                    "早呀~ 新的一天，先伸个懒腰吧！"
                } else {
                    "早安呀，吃点早餐再开始忙吧~"
                }
                .into(),
                Topic::Lunch => "到饭点啦，先好好吃饭，忙碌也等得起~".into(),
                Topic::Afternoon => "下午好呀~ 眨眨眼，看看远处再继续吧~".into(),
                Topic::Evening => "傍晚好呀，忙了一天，给自己松口气吧~".into(),
                Topic::Cpu => format!(
                    "CPU这会儿约{:.0}%在忙，小雨陪你等一等~",
                    c.widgets.cpu_percent
                ),
                Topic::Ram => format!(
                    "内存已用约{:.0}%，可以收起不用的程序呀~",
                    c.widgets.ram_percent
                ),
                Topic::Network => "网络正在传输数据呢，小雨陪你等一等~".into(),
                Topic::Media => format!(
                    "刚才的《{}》，你还想再听一遍吗~",
                    c.media.title.chars().take(10).collect::<String>()
                ),
                Topic::Missing => "天气还没准备好，等有消息了我再告诉你呀~".into(),
            }
        };
        let expression = match topic {
            Topic::Downpour | Topic::Storm | Topic::Fog | Topic::Wind => Expression::Curious,
            Topic::Night => Expression::Sleepy,
            Topic::Rain | Topic::Cold | Topic::Heat | Topic::Dry | Topic::Snow => Expression::Love,
            _ => Expression::Happy,
        };
        Reply { text, expression }
    }
}
impl DecisionProvider for OfflineAgent {
    fn decide(&mut self, c: &AgentContext<'_>, trigger: Trigger) -> Option<Reply> {
        if self.last.is_some_and(|t| {
            c.now.saturating_duration_since(t)
                < Duration::from_secs(if trigger == Trigger::Asked { 3 } else { 90 })
        }) {
            return None;
        }
        if self.day != c.day {
            self.day = c.day;
            self.greeted = 0;
        }
        let mut topics = [None; COUNT];
        let mut n = 0;
        let mut add = |condition: bool, topic| {
            if condition {
                topics[n] = Some(topic);
                n += 1;
            }
        };
        if let Some(w) = c.weather() {
            add(w.condition.contains("暴雨"), Topic::Downpour);
            add(w.icon == WeatherIcon::Storm, Topic::Storm);
            add(w.icon == WeatherIcon::Rain, Topic::Rain);
            add(w.icon == WeatherIcon::Snow, Topic::Snow);
            add(
                w.icon == WeatherIcon::Fog
                    || w.visibility_km
                        .is_some_and(|v| v.is_finite() && (0.0..1.0).contains(&v)),
                Topic::Fog,
            );
            add(w.wind_kmh.is_finite() && w.wind_kmh >= 40.0, Topic::Wind);
            add(w.feels_like_c <= 10.0, Topic::Cold);
            add(w.feels_like_c >= 32.0, Topic::Heat);
            add(w.humidity > 0 && w.humidity < 30, Topic::Dry);
            add(
                w.hourly
                    .iter()
                    .take(5)
                    .any(|h| matches!(h.icon, WeatherIcon::Rain | WeatherIcon::Storm))
                    && !matches!(w.icon, WeatherIcon::Rain | WeatherIcon::Storm),
                Topic::SoonRain,
            );
            add(
                matches!((w.temp_max_c,w.temp_min_c),(Some(hi),Some(lo)) if hi.is_finite() && lo.is_finite() && hi-lo>=10.0),
                Topic::Swing,
            );
        }
        if let Some(w)=c.weather() {
            add((18.0..28.0).contains(&w.feels_like_c) && matches!(w.icon,WeatherIcon::ClearDay|WeatherIcon::PartlyCloudy),Topic::Pleasant);
        }
        let slot = match c.hour * 60 + c.minute {
            0..=299 | 1380..=1439 => Some((0, Topic::Night)),
            300..=659 => Some((1, Topic::Morning)),
            690..=809 => Some((2, Topic::Lunch)),
            840..=1079 => Some((3, Topic::Afternoon)),
            1080..=1379 => Some((4, Topic::Evening)),
            _ => None,
        };
        if let Some((bit, topic)) = slot {
            add(self.greeted & (1 << bit) == 0, topic);
        }
        if trigger == Trigger::Asked {
            if let Some(w) = c.weather() {
                add(true, Topic::Weather);
                add(
                    (18.0..28.0).contains(&w.feels_like_c)
                        && matches!(w.icon, WeatherIcon::ClearDay | WeatherIcon::PartlyCloudy),
                    Topic::Pleasant,
                );
            }
            add(
                c.config.resource_widget_enabled
                    && c.config.resource_show_ram
                    && (85.0..=100.0).contains(&c.widgets.ram_percent)
                    && c.widgets.ram_total_gb > 0.0,
                Topic::Ram,
            );
            add(
                c.config.resource_widget_enabled
                    && c.config.resource_show_cpu
                    && (85.0..=100.0).contains(&c.widgets.cpu_percent),
                Topic::Cpu,
            );
            add(
                c.config.network_widget_enabled
                    && c.widgets.net_active_ifaces > 0
                    && c.widgets.rx_bps.is_finite()
                    && c.widgets.tx_bps.is_finite()
                    && c.widgets.rx_bps + c.widgets.tx_bps > 1024.0 * 1024.0,
                Topic::Network,
            );
            add(!c.media.title.is_empty(), Topic::Media);
            add(c.weather().is_none(), Topic::Missing);
        }
        for topic in topics.into_iter().flatten() {
            if self.available(topic, c, trigger) {
                if let Some((bit, t)) = slot {
                    if topic == t {
                        self.greeted |= 1 << bit;
                    }
                }
                return Some(self.reply(topic, c));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn facts(now: Instant) -> (AppConfig, WidgetSnapshot, MediaSnapshot) {
        let mut cfg = AppConfig::default();
        cfg.weather_widget_enabled = true;
        let mut widgets = WidgetSnapshot::default();
        widgets.weather = WeatherData {
            valid: true,
            fetched_at: Some(now),
            city: "屯昌".into(),
            temp_c: 24.0,
            feels_like_c: 24.0,
            humidity: 60,
            ..Default::default()
        };
        (cfg, widgets, MediaSnapshot::default())
    }
    fn context<'a>(now:Instant, config:&'a AppConfig, widgets:&'a WidgetSnapshot, media:&'a MediaSnapshot)->AgentContext<'a> {
        AgentContext{now,day:20261208,hour:10,minute:0,config,widgets,media}
    }
    #[test]
    fn weather_is_grounded_fresh_and_city_aware() {
        let now = Instant::now();
        let (mut cfg, mut w, m) = facts(now);
        w.weather.icon = WeatherIcon::Rain;
        let reply = OfflineAgent::default()
            .decide(&context(now, &cfg, &w, &m), Trigger::Ambient)
            .unwrap();
        assert!(reply.text.contains("屯昌") && reply.text.contains("带上伞"));
        w.weather.fetched_at = Some(now - Duration::from_secs(3601));
        assert!(!OfflineAgent::default()
            .decide(&context(now, &cfg, &w, &m), Trigger::Asked)
            .unwrap()
            .text
            .contains("屯昌"));
        w.weather.fetched_at = Some(now);
        cfg.weather_widget_enabled = false;
        assert!(!OfflineAgent::default()
            .decide(&context(now, &cfg, &w, &m), Trigger::Asked)
            .unwrap()
            .text
            .contains("下雨"));
        cfg.weather_widget_enabled = true;
        w.weather.temp_c = f32::NAN;
        assert!(context(now, &cfg, &w, &m).weather().is_none());
    }
    #[test]
    fn forecast_is_qualified_and_safety_precedes_small_talk() {
        let now = Instant::now();
        let (cfg, mut w, m) = facts(now);
        w.weather.hourly.push(crate::weather::HourlyForecast {
            hour_label: "13:00".into(),
            temp_c: 24.0,
            icon: WeatherIcon::Rain,
        });
        let c = AgentContext {
            now,
            day: 20261208,
            hour: 12,
            minute: 0,
            config: &cfg,
            widgets: &w,
            media: &m,
        };
        assert!(OfflineAgent::default()
            .decide(&c, Trigger::Ambient)
            .unwrap()
            .text
            .contains("可能有雨"));
        w.weather.condition = "暴雨".into();
        let c = context(now,&cfg,&w,&m);
        assert!(OfflineAgent::default()
            .decide(&c, Trigger::Ambient)
            .unwrap()
            .text
            .contains("暴雨"));
    }
    #[test]
    fn reminders_are_bounded_and_day_parts_do_not_repeat() {
        assert!(std::mem::size_of::<OfflineAgent>() < 1024);
        let now = Instant::now();
        let (mut cfg, w, m) = facts(now);
        cfg.weather_widget_enabled = false;
        let mut a = OfflineAgent::default();
        let c = AgentContext {
            now,
            day: 20261208,
            hour: 8,
            minute: 0,
            config: &cfg,
            widgets: &w,
            media: &m,
        };
        assert!(a.decide(&c, Trigger::Ambient).unwrap().text.contains("早"));
        assert!(a.decide(&c, Trigger::Ambient).is_none());
        let c = AgentContext {
            now: now + Duration::from_secs(7201),
            ..c
        };
        assert!(a.decide(&c, Trigger::Ambient).is_none());
        let c = AgentContext { day: 20261209, ..c };
        assert!(a.decide(&c, Trigger::Ambient).is_some());
    }
    #[test]
    fn missing_weather_and_telemetry_never_fabricate_measurements() {
        let now = Instant::now();
        let (mut cfg, mut w, m) = facts(now);
        w.weather.valid = false;
        cfg.resource_widget_enabled = true;
        cfg.network_widget_enabled = true;
        w.cpu_percent = f32::INFINITY;
        w.ram_percent = f32::NAN;
        w.rx_bps = f64::INFINITY;
        let c = AgentContext {
            now,
            day: 20261208,
            hour: 11,
            minute: 5,
            config: &cfg,
            widgets: &w,
            media: &m,
        };
        let text = OfflineAgent::default()
            .decide(&c, Trigger::Asked)
            .unwrap()
            .text;
        assert!(text.contains("天气还没准备好"));
        assert!(!text.contains('%'));
    }
}
