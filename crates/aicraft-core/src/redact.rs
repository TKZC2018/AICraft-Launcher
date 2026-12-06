//! 把不该出现在日志、终端、`{:?}` 里的东西挡掉。
//!
//! 这里只有一个朴素的想法：**凭证不该有「顺手打印一下」的机会**。
//! 令牌、refresh token、设备码这些都是短字符串，混在一条日志里根本看不出来，
//! 于是 `format!("{:?}", account)` 就成了最省事的泄露方式 —— 而且是在玩家
//! 把日志贴进 issue 之后才被发现。
//!
//! 三道闸：
//!
//! 1. [`Masked`] / [`withheld`]：给字段套一层，`{:?}` 出来只有长度。手写 `Debug` 时用它。
//! 2. [`redact_argv`]：启动命令行里只隐去真正带凭证的那几个位置。
//! 3. [`redact_body`] / [`redact_form`]：真要展示正文时，按键名把凭证那几格换掉。
//!
//! 最后一道是**兜底，不是防线**：键名黑名单总会漏 —— Xbox 的令牌键是大写的
//! `"Token"`，就漏过一次。所以默认做法是**根本不打印正文**（见
//! [`crate::transport::HttpResponse`] 的 `Debug`），只有确实要给人看错误详情的
//! 地方才过一遍过滤。
//!
//! 不假装这是加密：有心的读者当然能翻出真值。它挡的是「不经意」。

use std::fmt;

/// 隐去一段凭证，只留长度。
///
/// 长度是有用信息（能看出「有没有拿到令牌」、是不是空串），内容不是。
pub fn mask(secret: &str) -> String {
    if secret.is_empty() {
        return "<空>".to_string();
    }
    format!("<已隐去 {} 字符>", secret.chars().count())
}

/// 给 `Debug` 用的包装：打印时只剩长度。
///
/// ```ignore
/// f.debug_struct("Tokens")
///     .field("access_token", &Masked(&self.access_token))
///     .finish()
/// ```
pub struct Masked<'a>(pub &'a str);

impl fmt::Debug for Masked<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&mask(self.0))
    }
}

/// 启动命令行里带凭证的位置。
const SECRET_ARGS: &[&str] = &["--accessToken", "--session"];

/// 把启动命令行里带凭证的值换成隐去形式，其余原样。
///
/// `--show-cmd` / `--dry-run` 打印的就是这个：玩家要的是「它到底怎么起游戏的」，
/// 而不是自己的令牌被贴进截图。
pub fn redact_argv(argv: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(argv.len());
    let mut mask_next = false;
    for arg in argv {
        if mask_next {
            // `--session token:xxx` 这种取值前面还带个类型前缀：前缀留着，
            // 后面那串才是令牌。
            out.push(match arg.strip_prefix("token:") {
                Some(rest) => format!("token:{}", mask(rest)),
                None => mask(arg),
            });
            mask_next = false;
            continue;
        }
        if SECRET_ARGS.contains(&arg.as_str()) {
            mask_next = true;
            out.push(arg.clone());
            continue;
        }
        // `${auth_session}` 展开成 `token:<令牌>`：没有前置的参数名，只能认前缀
        if let Some(rest) = arg.strip_prefix("token:") {
            out.push(format!("token:{}", mask(rest)));
            continue;
        }
        out.push(arg.clone());
    }
    out
}

/// JSON 正文里会带凭证的键名。
///
/// **比较时忽略 ASCII 大小写**：Xbox Live / XSTS 的响应里键是大写的 `"Token"`，
/// 早先只认小写，那两个令牌一路漏过过滤。带下划线与驼峰两种写法仍然都要列 ——
/// 忽略大小写解决不了 `access_token` 与 `accessToken` 的差别。
const SECRET_KEYS: &[&str] = &[
    "access_token",
    "accessToken",
    "refresh_token",
    "refreshToken",
    "client_token",
    "clientToken",
    "identity_token",
    "identityToken",
    "id_token",
    "idToken",
    "device_code",
    "deviceCode",
    "token",
    "password",
];

/// `rest` 是不是以 `"键"` 开头（键名忽略大小写）。
///
/// 只在确认首字节是 `"` 之后才调它：绝大多数位置连引号都不是。
fn starts_with_key(rest: &str, key: &str) -> bool {
    let n = key.len() + 2;
    let Some(quoted) = rest.get(..n) else {
        return false;
    };
    let bytes = quoted.as_bytes();
    bytes[0] == b'"'
        && bytes[n - 1] == b'"'
        && rest
            .get(1..n - 1)
            .is_some_and(|inner| inner.eq_ignore_ascii_case(key))
}

/// 把一段 JSON 正文（服务器响应）里带凭证的值换成隐去形式。
///
/// 只认双引号包着的字符串值，别的原样留着：这是一层「别把令牌抄进日志」的
/// 过滤，不是 JSON 解析器。认不出的部分宁可留全，毕竟排查问题还要靠它。
pub fn redact_body(body: &str) -> String {
    let bytes = body.as_bytes();
    let mut out = String::with_capacity(body.len());
    let mut i = 0;
    while i < bytes.len() {
        // 先看这一个字节再谈比较：正文里绝大多数位置连引号都不是，
        // 逐个候选键拼 `"键"` 去比的话，每个字符都要分配好几次。
        if bytes[i] != b'"' {
            let ch = body[i..].chars().next().unwrap_or('\0');
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        let found = SECRET_KEYS
            .iter()
            .find(|key| starts_with_key(&body[i..], key));
        let Some(key) = found else {
            let ch = body[i..].chars().next().unwrap_or('\0');
            out.push(ch);
            i += ch.len_utf8();
            continue;
        };
        // `"键"` 之后允许有空白，再必须是冒号
        let mut j = i + key.len() + 2;
        while j < bytes.len() && (bytes[j] as char).is_ascii_whitespace() {
            j += 1;
        }
        if j >= bytes.len() || bytes[j] != b':' {
            let ch = body[i..].chars().next().unwrap_or('\0');
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        j += 1;
        while j < bytes.len() && (bytes[j] as char).is_ascii_whitespace() {
            j += 1;
        }
        out.push_str(&body[i..j]);
        if j < bytes.len() && bytes[j] == b'\"' {
            // 找到配对的收尾引号（跳过反斜杠转义）
            let mut k = j + 1;
            while k < bytes.len() {
                if bytes[k] == b'\\' {
                    k += 2;
                    continue;
                }
                if bytes[k] == b'\"' {
                    break;
                }
                k += 1;
            }
            let end = k.min(bytes.len());
            out.push('"');
            out.push_str(&mask(&body[j + 1..end]));
            out.push('"');
            i = (end + 1).min(bytes.len());
        } else {
            i = j;
        }
    }
    out
}

/// 完全不打印正文，只留长度。
///
/// 给「这条东西不该出现在日志里」的场合用 —— 比如 HTTP 响应体。
/// 和 [`mask`] 的区别只在措辞：`mask` 说的是「这是凭证，我把它遮了」，
/// 这里说的是「我连看都没打算看」。
pub fn withheld(text: &str) -> String {
    format!("<{} 字符，不打印>", text.chars().count())
}

/// 表单正文里会带凭证的键名（`application/x-www-form-urlencoded`）。
///
/// 比 JSON 那份多了几个：`code`（授权码，换令牌用）、`code_verifier`
/// （PKCE 的那一半）与 `authorization`（头里的 `Bearer …`）。`user_code`
/// 故意不在里面 —— 那是要念给玩家听的。
///
/// `client_secret` 只在表单这份名单上：它是应用自己的密钥，一旦真的在
/// 请求正文里出现（换成 confidential client 就会），漏进日志的后果和令牌一样。
const SECRET_FORM_KEYS: &[&str] = &[
    "access_token",
    "refresh_token",
    "client_token",
    "identity_token",
    "id_token",
    "device_code",
    "code",
    "code_verifier",
    "password",
    "client_secret",
    "authorization",
];

/// 把一段表单正文（`a=1&b=2`）里带凭证的值换成隐去形式。
///
/// 现在请求正文还不进日志，所以这不是当下的漏洞；可一旦有人顺手写了
/// `trace("{:?}", request)`，`refresh_token=` 与 `code_verifier=` 就会直接
/// 躺在日志里。留着这个变体，是为了那天不至于无路可走。
///
/// 只看**键名原文**，不先做百分号解码：键被编码成 `client%5Fsecret` 时这里
/// 认不出来。这是有意留白 —— 解码要处理 `+`、大小写与非法序列，做半套比不做
/// 更让人误以为安全；而真实的表单键名不会有人去编码。
///
/// 值的 `Bearer ` 前缀照 [`redact_argv`] 的规矩留着：看得出是哪种凭证，
/// 但看不出是哪一串。
pub fn redact_form(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    for (index, part) in body.split('&').enumerate() {
        if index > 0 {
            out.push('&');
        }
        let Some((key, value)) = part.split_once('=') else {
            out.push_str(part);
            continue;
        };
        out.push_str(key);
        out.push('=');
        if !SECRET_FORM_KEYS
            .iter()
            .any(|known| key.trim().eq_ignore_ascii_case(known))
        {
            out.push_str(value);
            continue;
        }
        match value.split_once(' ') {
            Some((scheme, rest)) if scheme.eq_ignore_ascii_case("bearer") => {
                out.push_str(scheme);
                out.push(' ');
                out.push_str(&mask(rest));
            }
            _ => out.push_str(&mask(value)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_values_in_a_response_are_masked() {
        let raw = r#"{"access_token":"mc-token","expires_in":86400,"name":"Steve"}"#;
        let safe = redact_body(raw);
        assert!(!safe.contains("mc-token"), "令牌还在：{}", safe);
        assert!(safe.contains("86400"), "别的字段要留着：{}", safe);
        assert!(safe.contains("Steve"), "名字不是凭证：{}", safe);
    }

    #[test]
    fn non_secret_json_is_left_alone() {
        let raw = r#"{"status":"ok","path":"C:\\Users\\x"}"#;
        assert_eq!(redact_body(raw), raw);
    }

    #[test]
    fn a_malformed_body_does_not_panic() {
        assert_eq!(redact_body("not json at all"), "not json at all");
        // 半截正文：认出了键但没有值，原样留着不 panic 就行
        let _ = redact_body("{\"token\":");
    }

    #[test]
    fn masking_keeps_the_length_but_not_the_value() {
        assert_eq!(mask(""), "<空>");
        assert_eq!(mask("abcd"), "<已隐去 4 字符>");
        assert!(!mask("mc-token").contains("mc"));
        // 长度按字符数算，不是字节数
        assert_eq!(mask("令牌"), "<已隐去 2 字符>");
    }

    #[test]
    fn the_debug_wrapper_never_prints_the_secret() {
        let text = format!("{:?}", Masked("super-secret"));
        assert!(!text.contains("super"), "实际是：{}", text);
        assert!(text.contains("12"), "该留下长度：{}", text);
    }

    #[test]
    fn argv_keeps_everything_except_the_token_values() {
        let argv: Vec<String> = [
            "-Xmx4G",
            "--accessToken",
            "mc-token",
            "--session",
            "token:mc-token",
            "--username",
            "Steve",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();

        let safe = redact_argv(&argv);
        assert_eq!(safe.len(), argv.len(), "长度不该变，否则命令行对不上");
        let joined = safe.join(" ");
        assert!(!joined.contains("mc-token"), "令牌还在：{}", joined);
        // 非凭证部分原样保留
        assert!(joined.contains("-Xmx4G"));
        assert!(joined.contains("--username Steve"));
        assert!(joined.contains("--accessToken <已隐去"));
        assert!(joined.contains("token:<已隐去"));
    }

    #[test]
    fn an_offline_placeholder_token_is_masked_too() {
        // 离线账号的令牌是 32 个 0，隐去它不影响排查 —— 一致比「聪明的例外」好
        let argv: Vec<String> = ["--accessToken", &"0".repeat(32)]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let safe = redact_argv(&argv);
        assert!(safe[1].contains("32"), "实际是：{}", safe[1]);
    }

    #[test]
    fn the_xbox_token_is_masked_even_though_its_key_is_capitalised() {
        // XBL / XSTS 的响应里键就是大写的 `"Token"`：只认小写的话这两个
        // 令牌一路漏过去，而这正是当初漏掉的那个洞。
        let raw = r#"{"Token":"xbl-secret","DisplayClaims":{"xui":[{"uhs":"uhs-1"}]}}"#;
        let safe = redact_body(raw);
        assert!(!safe.contains("xbl-secret"), "令牌还在：{}", safe);
        assert!(safe.contains("uhs-1"), "user hash 不是凭证：{}", safe);
    }

    #[test]
    fn the_newer_keys_are_masked_too() {
        // `code`（授权码）只出现在表单与回调查询串里，JSON 响应里没有它 ——
        // 所以它只在 `SECRET_FORM_KEYS` 那份名单上。
        let raw = r#"{"id_token":"id-1","device_code":"dev-1","password":"pw-1"}"#;
        let safe = redact_body(raw);
        for secret in ["id-1", "dev-1", "pw-1"] {
            assert!(!safe.contains(secret), "{} 还在：{}", secret, safe);
        }
    }

    #[test]
    fn a_form_body_keeps_its_shape_but_loses_the_secrets() {
        let raw = "grant_type=refresh_token&refresh_token=rt-secret&client_id=abc";
        let safe = redact_form(raw);
        assert!(!safe.contains("rt-secret"), "令牌还在：{}", safe);
        assert!(
            safe.contains("grant_type=refresh_token"),
            "键名要留着：{}",
            safe
        );
        assert!(safe.contains("client_id=abc"), "非凭证的值不动：{}", safe);
        assert_eq!(safe.matches('&').count(), 2, "分段数不该变：{}", safe);
    }

    #[test]
    fn a_bearer_prefix_survives_the_form_scrub() {
        let safe = redact_form("authorization=Bearer abc.def.ghi");
        assert!(!safe.contains("abc.def.ghi"), "令牌还在：{}", safe);
        assert!(
            safe.starts_with("authorization=Bearer "),
            "前缀要留着：{}",
            safe
        );
    }

    #[test]
    fn a_client_secret_in_a_form_is_masked() {
        let safe = redact_form("client_id=abc&client_secret=cs-secret");
        assert!(!safe.contains("cs-secret"), "应用密钥还在：{}", safe);
        assert!(safe.contains("client_id=abc"), "别的值不动：{}", safe);
        // 键被百分号编码之后认不出来，这是已知的留白（见 redact_form 的注释）
        assert_eq!(
            redact_form("client%5Fsecret=cs-secret"),
            "client%5Fsecret=cs-secret"
        );
    }

    /// 键和冒号之间隔着空白也认得出。
    #[test]
    fn whitespace_after_the_key_does_not_hide_it() {
        let raw = "{\"token\"  :  \"secret-1\"}";
        let safe = redact_body(raw);
        assert!(!safe.contains("secret-1"), "令牌还在：{}", safe);
        assert!(
            safe.contains('{') && safe.contains('}'),
            "结构要留着：{}",
            safe
        );
    }

    /// 值里带转义引号：收尾引号要跳过它，不能在半路截断。
    #[test]
    fn an_escaped_quote_does_not_end_the_value_early() {
        let raw = r#"{"password":"a\"b","name":"Steve"}"#;
        let safe = redact_body(raw);
        assert!(!safe.contains("a\\\"b"), "值还在：{}", safe);
        assert!(safe.contains("Steve"), "后面的字段不该被吞：{}", safe);
    }

    /// 值被截断到正文末尾（半截响应）：认得出、遮得住、不 panic。
    #[test]
    fn a_value_cut_off_at_the_end_is_still_masked() {
        let raw = "{\"token\":\"half-secret";
        let safe = redact_body(raw);
        assert!(!safe.contains("half-secret"), "令牌还在：{}", safe);
    }

    /// 中文的键名不认得（不在名单上），中文的值照样按字符数遮。
    #[test]
    fn a_chinese_value_is_masked_by_characters() {
        let raw = "{\"password\":\"密码值\"}";
        let safe = redact_body(raw);
        assert!(!safe.contains("密码值"), "值还在：{}", safe);
        assert!(safe.contains("3 字符"), "按字符数算长度：{}", safe);
    }

    #[test]
    fn a_withheld_body_only_keeps_its_length() {
        assert_eq!(withheld(""), "<0 字符，不打印>");
        assert_eq!(withheld("令牌"), "<2 字符，不打印>");
    }
}
