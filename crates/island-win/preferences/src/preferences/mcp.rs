use super::{Command, Panel, ui::*};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable,
    button::ButtonVariants,
    input::{InputEvent, InputState},
};
use island_core::prefs::window::{McpEdit, McpStatus};

pub(super) enum McpField {
    Token,
    Port,
}

fn parse_port(text: &str) -> Option<u16> {
    if !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok().filter(|&port| port != 0)
}

impl Panel {
    pub(super) fn clear_mcp_input(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, input)) = self.mcp_input.take() {
            // 清空编辑和撤销记录。离开页面不能隐式保存令牌或端口。
            input.update(cx, |state, cx| state.set_value("", w, cx));
            self.focus.focus(w, cx);
            cx.notify();
        }
    }

    fn edit_mcp_input(&mut self, field: McpField, w: &mut Window, cx: &mut Context<Self>) {
        let Some(status) = &self.snapshot.environment.mcp else {
            return;
        };
        let input = cx.new(|cx| match field {
            McpField::Token => InputState::new(w, cx)
                .masked(true)
                .placeholder("输入至少 32 个字符的随机令牌"),
            McpField::Port => {
                let mut state = InputState::new(w, cx).default_value(status.port.to_string());
                state.select_all(w, cx);
                state
            }
        });
        cx.subscribe_in(&input, w, |p, input, event: &InputEvent, w, cx| {
            let Some((field, current)) = &p.mcp_input else {
                return;
            };
            if input != current {
                return;
            }
            match event {
                InputEvent::Change if matches!(field, McpField::Port) => cx.notify(),
                InputEvent::PressEnter { shift: false, .. } => p.save_mcp_input(w, cx),
                _ => {}
            }
        })
        .detach();
        cx.focus_view(&input, w);
        self.mcp_input = Some((field, input));
        cx.notify();
    }

    fn save_mcp_input(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some((field, input)) = &self.mcp_input else {
            return;
        };
        if input.read(cx).is_composing() {
            return;
        }
        let value = input.read(cx).value();
        let edit = match field {
            McpField::Token => {
                if value.len() < 32 || !value.is_ascii() || value.contains(char::is_whitespace) {
                    self.error = Some("请使用至少 32 个字符、不含空格的随机 Bearer 令牌。".into());
                    cx.notify();
                    return;
                }
                McpEdit::Token(Some(value.to_string()))
            }
            McpField::Port => {
                let Some(port) = parse_port(&value) else {
                    return;
                };
                if self
                    .snapshot
                    .environment
                    .mcp
                    .as_ref()
                    .is_none_or(|s| s.port == port)
                {
                    return;
                }
                McpEdit::Port(port)
            }
        };
        if self.post(Command::Mcp(edit), cx).is_some() {
            self.clear_mcp_input(w, cx);
        }
    }

    fn mcp_buttons(&self, confirm: bool, disabled: bool, cx: &Context<Self>) -> Div {
        row()
            .child(
                button("mcp-cancel", "取消")
                    .on_click(cx.listener(|p, _, w, cx| p.clear_mcp_input(w, cx))),
            )
            .child(
                button("mcp-save", if confirm { "确认更换" } else { "保存" })
                    .primary()
                    .disabled(disabled)
                    .on_click(cx.listener(|p, _, w, cx| p.save_mcp_input(w, cx))),
            )
    }

    fn mcp_token(&self, saved: bool, locked: bool, cx: &Context<Self>) -> Div {
        let c = self.colors;
        if let Some((McpField::Token, input)) = &self.mcp_input {
            let edit = row()
                .w_full()
                .child(
                    focus_target(div())
                        .flex_1()
                        .min_w_0()
                        .child(text_box(input, "新的本机 MCP 令牌").disabled(locked)),
                )
                .child(self.mcp_buttons(saved, locked, cx));
            return column()
                .px(space::CARD_X)
                .py(space::CARD_Y)
                .child("本机令牌")
                .child(caption(
                    c,
                    if saved {
                        "更换后所有会话立即结束。请同步更新客户端的 Bearer 令牌。"
                    } else {
                        "请用密码管理器生成专用的随机令牌，并在客户端设置相同的 Bearer 令牌。"
                    },
                ))
                .child(edit);
        }
        let controls =
            row()
                .child(
                    button(
                        "mcp-edit",
                        if saved {
                            "更换令牌"
                        } else {
                            "设置令牌"
                        },
                    )
                    .disabled(locked || self.mcp_input.is_some())
                    .on_click(cx.listener(|p, _, w, cx| p.edit_mcp_input(McpField::Token, w, cx))),
                )
                .when(saved, |d| {
                    d.child(button("mcp-delete", "删除令牌").disabled(locked).on_click(
                        cx.listener(|p, _, w, cx| {
                            p.confirm(
                                "删除本机 MCP 令牌？".into(),
                                "这会关闭本机入口并结束所有会话。已选择的开放项会保留。".into(),
                                "删除",
                                Command::Mcp(McpEdit::Token(None)),
                                w,
                                cx,
                            )
                        }),
                    ))
                });
        let hint = if saved {
            "已保存在 Windows 凭据管理器中。"
        } else {
            "请先设置专用的随机令牌，再开启本机入口。"
        };
        setting(c, "本机令牌", Some(hint), controls)
    }

    fn mcp_address(&self, status: &McpStatus, locked: bool, cx: &Context<Self>) -> Div {
        let c = self.colors;
        if let Some((McpField::Port, input)) = &self.mcp_input {
            let port = parse_port(&input.read(cx).value());
            let hint = if port.is_none() {
                caption(c, "请输入 1 到 65535 之间的整数。").text_color(c.danger)
            } else if status.listening {
                caption(c, "更换成功后将结束所有会话，请同步更新客户端地址。")
            } else {
                caption(c, "更换后请在客户端使用新地址。")
            };
            let disabled = locked || port.is_none() || port == Some(status.port);
            let controls = row()
                .child(
                    focus_target(div())
                        .w(field::NUMBER)
                        .child(text_box(input, "本机 MCP 端口号").disabled(locked)),
                )
                .child(self.mcp_buttons(status.listening, disabled, cx));
            return setting_row("端口号（1–65535）", Some(hint), controls);
        }
        let url = format!("http://127.0.0.1:{}/mcp", status.port);
        let copy = button("mcp-copy", "复制 URL")
            .disabled(!status.listening)
            .on_click(cx.listener({
                let url = url.clone();
                move |p, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
                    p.completed("已复制本机 MCP 地址".into(), cx);
                }
            }));
        let edit = button("mcp-port", "更换端口")
            .disabled(locked || self.mcp_input.is_some())
            .on_click(cx.listener(|p, _, w, cx| p.edit_mcp_input(McpField::Port, w, cx)));
        setting(
            c,
            "Streamable HTTP 地址",
            Some(&url),
            row().child(copy).child(edit),
        )
    }

    fn mcp_connection(&self, status: &McpStatus, locked: bool, cx: &Context<Self>) -> Div {
        let c = self.colors;
        let label = if status.listening {
            "正在监听"
        } else if status.enabled {
            "未能启动"
        } else {
            "已关闭"
        };
        let enabled = toggle(
            "mcp-enable",
            "开启本机 MCP",
            status.enabled,
            locked || (!status.token_set && !status.enabled),
            cx.listener(|p, &on, _, cx| p.send(Command::Mcp(McpEdit::Enable(on)), cx)),
        );
        let controls = row()
            .gap(space::LG)
            .child(caption(c, label).when(status.listening, |d| d.text_color(c.positive)))
            .child(enabled);
        let connection = group(c)
            .child(setting(
                c,
                "开启本机 MCP",
                Some("仅供受信任的本机客户端使用。关闭后结束所有会话，保留开放范围。"),
                controls,
            ))
            .child(setting_divider(c))
            .child(self.mcp_token(status.token_set, locked, cx))
            .child(setting_divider(c))
            .child(self.mcp_address(status, locked, cx));
        column()
            .child(connection)
            .when_some(status.error.as_ref(), |d, error| {
                d.child(
                    info_bar(c, Severity::Warning, error.clone()).child(
                        self.action("mcp-retry", "重试", Command::Mcp(McpEdit::Retry), cx)
                            .disabled(locked),
                    ),
                )
            })
    }

    pub(super) fn mcp_page(&self, cx: &Context<Self>) -> Div {
        let c = self.colors;
        let page = column().gap(space::SECTION).child(title("本机 MCP"));
        let Some(status) = &self.snapshot.environment.mcp else {
            return page.child(info_bar(c, Severity::Info, "本机 MCP 入口暂不可用。"));
        };
        let locked = self.mcp_serial > self.received;
        let count = status.items.iter().filter(|item| item.granted).count();
        let mut page = page
            .child(self.mcp_connection(status, locked, cx))
            .child(column()
                .child(section_header(c, heading(format!("开放范围 · 已选 {count} 项"))))
                .child(caption(c, "持有同一令牌的客户端共享开放项。插件运行并登记后才可用，客户端可能需要刷新或重连。"))
                .child(caption(c, "这里只限制外部直接访问。已开放的插件仍可用自己的身份调用其他插件未对外开放的内部服务。")));
        if status.items.is_empty() {
            return page.child(empty(c, "\u{e968}", "暂无插件声明 MCP 能力"));
        }
        for items in status.items.chunk_by(|a, b| a.plugin == b.plugin) {
            let id = &items[0].plugin;
            let name = self
                .snapshot
                .plugins
                .iter()
                .find(|p| p.id == *id)
                .map_or_else(|| id.to_string(), |p| p.name.clone());
            let mut rows = group(c);
            for (index, item) in items.iter().enumerate() {
                let grant = item.key.clone();
                let control = toggle(
                    key(("mcp-grant", &grant)),
                    format!("对外开放{}", item.label),
                    item.granted,
                    locked || (!item.granted && self.snapshot.scanning),
                    cx.listener(move |p, &value, _, cx| {
                        p.send(Command::Mcp(McpEdit::Grant(grant.clone(), value)), cx)
                    }),
                );
                rows = rows
                    .when(index != 0, |d| d.child(setting_divider(c)))
                    .child(setting(
                        c,
                        item.label.clone(),
                        Some(&item.description),
                        control,
                    ));
            }
            page = page.child(section(name, rows));
        }
        page
    }
}
