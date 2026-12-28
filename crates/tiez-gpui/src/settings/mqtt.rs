use super::*;
use crate::mqtt::{Command as Mqtt, Draft, FIELDS, STATUS_KEY};

impl SettingsModel {
    pub(super) fn mqtt_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let enabled = self.val_bool("mqtt_enabled");
        let notify = self.form.mqtt_notify.unwrap_or_else(|| self.val("mqtt_notification_enabled") != "false");
        let mut root = v_flex().w_full().flex_none().gap_2()
            .child(section_title(tr("验证码同步")))
            .child(note(format!("{} · {}", if enabled { tr("已启用") } else { tr("未启用") }, self.val(STATUS_KEY)), cx))
            .child(note(tr("只收 4–8 位数字验证码。最新验证码最多保留 5 分钟，点击卡片输入一次后即移除。断开或重配会清除。不会保存整条消息、写入云端或自动覆盖剪贴板。"), cx));
        if enabled {
            root = root.child(nav_card("mqtt-off", tr("关闭并断开"), tr("保留连接设置。"), cx.listener(|m, _, _, cx| {
                m.submit(Command::Mqtt(Mqtt::Disable), cx);
            }), cx)).child(nav_card("mqtt-retry", tr("按已保存配置重连"), "", cx.listener(|m, _, _, cx| {
                m.submit(Command::Mqtt(Mqtt::Retry), cx);
            }), cx));
        }
        for (key, label) in FIELDS {
            root = root.child(self.field(key, label, self.val(key), false, window, cx));
        }
        root.child(note(tr("订阅主题及其子主题。留空时自动生成主题和客户端 ID。请优先使用 wss:// 或 mqtts://，明文连接只能匿名使用。"), cx))
            .child(self.field("mqtt-user", tr("用户名（隐藏）"), String::new(), true, window, cx))
            .child(self.field("mqtt-password", tr("密码（隐藏）"), String::new(), true, window, cx))
            .child(note(tr("两项都留空则沿用已保存的凭据。改动地址时需重新填写或清除。"), cx))
            .child(nav_card("mqtt-clear", if self.form.mqtt_clear { tr("保存时清除凭据 ✓") } else { tr("保存时清除凭据") },
                tr("清除后将尝试匿名连接。"), cx.listener(|m, _, _, cx| {
                    if !m.form.busy { m.form.mqtt_clear = !m.form.mqtt_clear; cx.notify(); }
                }), cx))
            .child(nav_card("mqtt-notify", if notify { tr("接收通知已开启") } else { tr("接收通知已关闭") },
                tr("点击切换，保存后生效。通知不包含验证码。"), cx.listener(move |m, _, _, cx| {
                    if !m.form.busy { m.form.mqtt_notify = Some(!notify); cx.notify(); }
                }), cx))
            .child(nav_card("mqtt-connect", tr("保存并启用"), "", cx.listener(move |m, _, _, cx| {
                let draft = Draft {
                    values: FIELDS.into_iter().map(|(key, _)| (key.to_owned(), m.value(key, cx))).collect(),
                    user: m.value("mqtt-user", cx), password: m.value("mqtt-password", cx),
                    clear: m.form.mqtt_clear, notify,
                };
                m.submit(Command::Mqtt(Mqtt::Connect(draft)), cx);
            }), cx))
            .when_some(self.hint.clone(), |root, hint| root.child(note(hint, cx))).into_any_element()
    }
}
