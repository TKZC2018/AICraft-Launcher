//! Xbox Live 与 Minecraft 服务链路。
//!
//! 拿到微软账号的 access token 之后，还要再过三跳才能换到能进游戏的
//! Minecraft 令牌：
//!
//! 1. `user.auth.xboxlive.com/user/authenticate` —— 用微软令牌换 Xbox Live 令牌（XBL）；
//! 2. `xsts.auth.xboxlive.com/xsts/authorize` —— 用 XBL 换 XSTS 令牌，
//!    顺带拿到 user hash（uhs）；
//! 3. `api.minecraftservices.com/authentication/login_with_xbox` ——
//!    用 `XBL3.0 x=<uhs>;<xsts>` 换 Minecraft 令牌；
//! 4. `GET /minecraft/profile` —— 确认这个账号**买了游戏**。
//!
//! 第 2 跳的失败最需要翻译：Xbox 用 `XErr` 数字告诉你具体原因
//! （没建档案 / 地区不支持 / 未成年），直接甩给用户一串数字没人看得懂。

use crate::json::{self, Json};

use super::store::seconds_field;
use super::{json_escape, AuthError, AuthErrorKind, Http};

const XBL_AUTH: &str = "https://user.auth.xboxlive.com/user/authenticate";
const XSTS_AUTH: &str = "https://xsts.auth.xboxlive.com/xsts/authorize";
const MC_LOGIN: &str = "https://api.minecraftservices.com/authentication/login_with_xbox";
const MC_PROFILE: &str = "https://api.minecraftservices.com/minecraft/profile";
/// 这个账号名下有哪些授权。档案 404 之后靠它区分「没买 / Game Pass / 有授权没档案」。
const MC_ENTITLEMENTS: &str = "https://api.minecraftservices.com/entitlements/mcstore";

/// Xbox Live 令牌及其对应的 user hash。
///
/// `Debug` 手写：令牌只打长度（见 [`crate::redact`]）。
#[derive(Clone, PartialEq)]
pub struct XboxTokens {
    pub token: String,
    /// XSTS 返回的 `DisplayClaims.xui[0].uhs`，登录 Minecraft 时要用。
    pub user_hash: String,
}

impl std::fmt::Debug for XboxTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("XboxTokens")
            .field("token", &crate::redact::Masked(&self.token))
            .field("user_hash", &self.user_hash)
            .finish()
    }
}

/// Minecraft 服务令牌。
#[derive(Clone, PartialEq)]
pub struct MinecraftToken {
    pub access_token: String,
    /// 有效期（秒），微软一般给 86400。
    pub expires_in: u64,
}

impl std::fmt::Debug for MinecraftToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MinecraftToken")
            .field("access_token", &crate::redact::Masked(&self.access_token))
            .field("expires_in", &self.expires_in)
            .finish()
    }
}

/// 玩家的 Minecraft 档案。
#[derive(Debug, Clone, PartialEq)]
pub struct Profile {
    /// 32 位无连字符的 UUID。
    pub id: String,
    pub name: String,
}

/// 用微软账号令牌换 Xbox Live 令牌。
///
/// `RpsTicket` 必须是 `d=<token>` 形式，少了 `d=` 前缀会直接 400。
pub fn authenticate(
    http: &dyn Http,
    msa_access_token: &str,
) -> Result<XboxTokens, AuthError> {
    let body = format!(
        r#"{{"Properties":{{"AuthMethod":"RPS","SiteName":"user.auth.xboxlive.com","RpsTicket":"d={}"}},"RelyingParty":"http://auth.xboxlive.com","TokenType":"JWT"}}"#,
        json_escape(msa_access_token)
    );

    let resp = http
        .post_json(XBL_AUTH, &body)
        .map_err(AuthError::network)?;
    if !resp.is_success() {
        return Err(AuthError::http_at("换 Xbox Live 令牌", resp.status, &resp.body));
    }

    xbox_token_response("Xbox Live", &resp.body)
}

/// 两跳 Xbox 令牌接口的响应长得一模一样：`Token` 加 `DisplayClaims.xui[0].uhs`。
///
/// 从前 authenticate 与 authorize 各抄一份解析，改一处漏一处就会让其中一跳
/// 悄悄退回旧行为。`label` 只用于报错时区分是哪一跳。
fn xbox_token_response(label: &str, body: &str) -> Result<XboxTokens, AuthError> {
    let json = parse_body(body)?;
    let token = str_at(&json, &["Token"])
        .ok_or_else(|| AuthError::protocol(format!("{} 响应里没有 Token", label)))?;
    let uhs = str_at(&json, &["DisplayClaims", "xui", "0", "uhs"])
        .ok_or_else(|| AuthError::protocol(format!("{} 响应里没有 user hash", label)))?;

    Ok(XboxTokens {
        token: token.to_string(),
        user_hash: uhs.to_string(),
    })
}

/// 用 Xbox Live 令牌换 XSTS 令牌。
///
/// `SandboxId` 必须是 `RETAIL`；`RelyingParty` 必须是
/// `rp://api.minecraftservices.com/`，这两处写错都会被拒。
pub fn authorize(http: &dyn Http, xbl: &XboxTokens) -> Result<XboxTokens, AuthError> {
    let body = format!(
        r#"{{"Properties":{{"SandboxId":"RETAIL","UserTokens":["{}"]}},"RelyingParty":"rp://api.minecraftservices.com/","TokenType":"JWT"}}"#,
        json_escape(&xbl.token)
    );

    let resp = http
        .post_json(XSTS_AUTH, &body)
        .map_err(AuthError::network)?;
    if !resp.is_success() {
        return Err(AuthError::http_at("换 XSTS 令牌", resp.status, &resp.body));
    }

    xbox_token_response("XSTS", &resp.body)
}

/// 用 XSTS 令牌换 Minecraft 访问令牌。
pub fn login_with_xbox(
    http: &dyn Http,
    xsts: &XboxTokens,
) -> Result<MinecraftToken, AuthError> {
    let identity = format!("XBL3.0 x={};{}", xsts.user_hash, xsts.token);
    let body = format!(
        r#"{{"identityToken":"{}"}}"#,
        json_escape(&identity)
    );

    let resp = http
        .post_json(MC_LOGIN, &body)
        .map_err(AuthError::network)?;
    if !resp.is_success() {
        // 401 通常意味着 XSTS 令牌已被消费或过期，重新走一遍即可。
        return Err(AuthError::http_at("登录 Minecraft 服务", resp.status, &resp.body));
    }

    let json = parse_body(&resp.body)?;
    let token = str_at(&json, &["access_token"])
        .ok_or_else(|| AuthError::protocol("Minecraft 登录响应里没有 access_token"))?;

    Ok(MinecraftToken {
        access_token: token.to_string(),
        expires_in: seconds_field(json.get("expires_in"), 86_400),
    })
}

/// 取玩家的 Minecraft 档案。
///
/// **404 是正常结果**，不能当成网络错误。但它的含义不止「没买」：
/// 有的账号买了却还没有档案（名字没设置过），有的账号只有 Game Pass 的
/// 授权、Java 版还没落到账号上。三种情况的下一步完全不同，所以这里再去
/// `entitlements/mcstore` 问一句「你名下有什么」。
pub fn fetch_profile(http: &dyn Http, token: &MinecraftToken) -> Result<Profile, AuthError> {
    let auth = format!("Bearer {}", token.access_token);
    let resp = http
        .get(MC_PROFILE, &[("Authorization", auth.as_str())])
        .map_err(AuthError::network)?;

    if resp.status == 404 {
        return Err(not_entitled(http, token, resp.body));
    }
    if !resp.is_success() {
        return Err(AuthError::http_at("读取 Minecraft 档案", resp.status, &resp.body));
    }

    let json = parse_body(&resp.body)?;
    let id = str_at(&json, &["id"])
        .ok_or_else(|| AuthError::protocol("档案响应里没有 id"))?;
    let name = str_at(&json, &["name"])
        .ok_or_else(|| AuthError::protocol("档案响应里没有 name"))?;

    Ok(Profile {
        id: id.to_string(),
        name: name.to_string(),
    })
}

/// 404 之后再去问一句「这个账号名下到底有什么」，把三种情况分开。
///
/// `entitlements/mcstore` 是 Minecraft 服务自己的授权清单接口，和买没买、
/// Game Pass 有没有生效都看它。查不出来（离线、状态码不对、正文不是 JSON）
/// 时不许猜 —— 猜错比说得含糊更伤人，所以退回原来那句模糊话术。
fn not_entitled(http: &dyn Http, token: &MinecraftToken, body: String) -> AuthError {
    match holdings(http, token) {
        Holdings::Bought => AuthError::new(
            AuthErrorKind::ProfileMissing,
            "这个账号有 Java 版授权，但 Minecraft 服务上没有它的档案",
            body,
        ),
        Holdings::GamePassOnly => AuthError::new(
            AuthErrorKind::GamePassNotActive,
            "这个账号只有 Game Pass 的授权，Java 版还没落到账号上",
            body,
        ),
        Holdings::Nothing => AuthError::new(
            AuthErrorKind::NotEntitled,
            "这个账号没有 Java 版授权（没买，或 Game Pass 已过期/还没生效）",
            body,
        ),
        Holdings::Unknown => AuthError::new(
            AuthErrorKind::NotEntitled,
            "这个账号还没有购买 Minecraft（没能确认是否有 Game Pass 授权）",
            body,
        ),
    }
}

/// `mcstore` 回的东西，我们只分辨这四种。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Holdings {
    /// 名下有正版授权（`product_minecraft` / `game_minecraft`）。
    Bought,
    /// 只看到 Game Pass 那类条目，正版授权还没落到账号上。
    GamePassOnly,
    /// 一条都没有。
    Nothing,
    /// 查不出来 —— 这时任何具体结论都是编的。
    Unknown,
}

fn holdings(http: &dyn Http, token: &MinecraftToken) -> Holdings {
    let auth = format!("Bearer {}", token.access_token);
    let resp = match http.get(MC_ENTITLEMENTS, &[("Authorization", auth.as_str())]) {
        Ok(resp) => resp,
        Err(_) => return Holdings::Unknown,
    };
    if !resp.is_success() {
        return Holdings::Unknown;
    }
    let Ok(json) = json::parse(&resp.body) else {
        return Holdings::Unknown;
    };
    let mut bought = false;
    let mut game_pass = false;
    if let Some(Json::Array(items)) = json.get("items") {
        for item in items {
            let Some(name) = item.get("name").and_then(|n| n.as_str()) else {
                continue;
            };
            let lower = name.to_ascii_lowercase();
            if lower == "product_minecraft" || lower == "game_minecraft" {
                bought = true;
            } else if lower.contains("pass") {
                game_pass = true;
            }
        }
    }
    if bought {
        Holdings::Bought
    } else if game_pass {
        Holdings::GamePassOnly
    } else {
        Holdings::Nothing
    }
}

/// 解析响应体；解析失败按协议错误处理。
fn parse_body(body: &str) -> Result<Json, AuthError> {
    json::parse(body).map_err(|e| AuthError::protocol(format!("响应不是合法 JSON：{}", e)))
}

/// 按路径取字符串。`xui` 是数组，所以路径里可以有数字下标。
fn str_at<'a>(value: &'a Json, path: &[&str]) -> Option<&'a str> {
    let mut current = value;
    for key in path {
        current = match current {
            Json::Array(items) => items.get(key.parse::<usize>().ok()?)?,
            other => other.get(key)?,
        };
    }
    current.as_str()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::HttpResponse;

    use crate::auth::testutil::MockHttp;

    fn ok(body: &str) -> HttpResponse {
        HttpResponse {
            status: 200,
            body: body.to_string(),
        }
    }

    #[test]
    fn xbl_request_uses_d_prefixed_rps_ticket() {
        let mock = MockHttp::new(vec![ok(
            r#"{"Token":"xbl-token","DisplayClaims":{"xui":[{"uhs":"uhs-1"}]}}"#,
        )]);
        let tokens = authenticate(&mock, "msa-token").unwrap();

        assert_eq!(tokens.token, "xbl-token");
        assert_eq!(tokens.user_hash, "uhs-1");

        let log = mock.log.borrow();
        assert_eq!(log[0].1, XBL_AUTH);
        assert!(log[0].2.contains(r#""RpsTicket":"d=msa-token""#));
        assert!(log[0].2.contains(r#""SiteName":"user.auth.xboxlive.com""#));
    }

    #[test]
    fn xsts_requires_retail_sandbox_and_minecraft_relying_party() {
        let mock = MockHttp::new(vec![ok(
            r#"{"Token":"xsts-token","DisplayClaims":{"xui":[{"uhs":"uhs-2"}]}}"#,
        )]);
        let xsts = authorize(
            &mock,
            &XboxTokens {
                token: "xbl-token".to_string(),
                user_hash: "uhs-1".to_string(),
            },
        )
        .unwrap();
        assert_eq!(xsts.token, "xsts-token");
        assert_eq!(xsts.user_hash, "uhs-2");

        let body = &mock.log.borrow()[0].2;
        assert!(body.contains(r#""SandboxId":"RETAIL""#));
        assert!(body.contains(r#""RelyingParty":"rp://api.minecraftservices.com/""#));
    }

    /// 两跳共用一份解析之后，缺字段的报错得说清是哪一跳。
    #[test]
    fn both_token_hops_share_one_parser() {
        let missing_token = xbox_token_response("XSTS", r#"{"DisplayClaims":{"xui":[{"uhs":"u"}]}}"#)
            .unwrap_err();
        assert!(missing_token.detail.contains("XSTS"));
        assert!(missing_token.detail.contains("Token"));

        let missing_uhs = xbox_token_response("Xbox Live", r#"{"Token":"t"}"#).unwrap_err();
        assert!(missing_uhs.detail.contains("Xbox Live"));
        assert!(missing_uhs.detail.contains("user hash"));
    }

    /// 空 uhs 数组也是「没有」：`xui[0]` 越界不能当成空字符串放行。
    #[test]
    fn an_empty_claim_list_is_not_a_user_hash() {
        let err = xbox_token_response("Xbox Live", r#"{"Token":"t","DisplayClaims":{"xui":[]}}"#)
            .unwrap_err();
        assert!(err.detail.contains("user hash"));
    }
    #[test]
    fn login_sends_xbl3_identity_token() {
        let mock = MockHttp::new(vec![ok(r#"{"access_token":"mc-token","expires_in":86400}"#)]);
        let token = login_with_xbox(
            &mock,
            &XboxTokens {
                token: "xsts-token".to_string(),
                user_hash: "uhs-2".to_string(),
            },
        )
        .unwrap();
        assert_eq!(token.access_token, "mc-token");
        assert_eq!(token.expires_in, 86_400);
        assert!(mock.log.borrow()[0]
            .2
            .contains(r#""identityToken":"XBL3.0 x=uhs-2;xsts-token""#));
    }

    #[test]
    fn profile_parses_uuid_and_name() {
        let mock = MockHttp::new(vec![ok(
            r#"{"id":"069a79f444e94726a5befca90e38aaf5","name":"Notch"}"#,
        )]);
        let profile = fetch_profile(
            &mock,
            &MinecraftToken {
                access_token: "mc-token".to_string(),
                expires_in: 86_400,
            },
        )
        .unwrap();
        assert_eq!(profile.id, "069a79f444e94726a5befca90e38aaf5");
        assert_eq!(profile.name, "Notch");
    }

    fn mc_token() -> MinecraftToken {
        MinecraftToken {
            access_token: "mc-token".to_string(),
            expires_in: 86_400,
        }
    }

    /// 404 之后那一次 `entitlements/mcstore` 的应答。
    fn not_found() -> HttpResponse {
        HttpResponse {
            status: 404,
            body: r#"{"error":"NOT_FOUND","errorMessage":"The server has not found anything matching the request URI"}"#.to_string(),
        }
    }

    fn holdings_reply(items: &str) -> HttpResponse {
        HttpResponse {
            status: 200,
            body: format!(r#"{{"items":[{}]}}"#, items),
        }
    }

    #[test]
    fn profile_404_means_not_entitled_when_nothing_is_held() {
        let mock = MockHttp::new(vec![not_found(), holdings_reply("")]);
        let err = fetch_profile(&mock, &mc_token()).unwrap_err();
        assert_eq!(err.kind, AuthErrorKind::NotEntitled);
        assert!(err.detail.contains("Java 版授权"));
        assert_eq!(mock.log.borrow()[1].1, MC_ENTITLEMENTS);
    }

    #[test]
    fn game_pass_only_is_not_reported_as_never_bought() {
        // 这条是重点：Game Pass 玩家拿到的 404 和「没买」一模一样，
        // 但让一个付过钱的人去买第二份，比说得含糊更糟。
        let mock = MockHttp::new(vec![
            not_found(),
            holdings_reply(r#"{"name":"product_game_pass_ultimate","signature":"x"}"#),
        ]);
        let err = fetch_profile(&mock, &mc_token()).unwrap_err();
        assert_eq!(err.kind, AuthErrorKind::GamePassNotActive);
        assert!(err.detail.contains("Game Pass"));
    }

    #[test]
    fn a_held_licence_without_a_profile_says_so() {
        let mock = MockHttp::new(vec![
            not_found(),
            holdings_reply(r#"{"name":"product_minecraft"},{"name":"game_minecraft"}"#),
        ]);
        let err = fetch_profile(&mock, &mc_token()).unwrap_err();
        assert_eq!(err.kind, AuthErrorKind::ProfileMissing);
        assert!(err.detail.contains("档案"));
    }

    #[test]
    fn a_real_licence_wins_over_a_game_pass_entitlement() {
        // 两个都有时必须按「已买」算：否则让买家去查订阅，越查越糊涂。
        let mock = MockHttp::new(vec![
            not_found(),
            holdings_reply(
                r#"{"name":"product_game_pass_ultimate"},{"name":"product_minecraft"}"#,
            ),
        ]);
        let err = fetch_profile(&mock, &mc_token()).unwrap_err();
        assert_eq!(err.kind, AuthErrorKind::ProfileMissing);
    }

    #[test]
    fn an_unreadable_entitlement_list_is_not_guessed() {
        // 查不出来就说查不出来。这里 mock 只剩一个 500，第二步会拿到它。
        let mock = MockHttp::new(vec![
            not_found(),
            HttpResponse {
                status: 500,
                body: String::from("boom"),
            },
        ]);
        let err = fetch_profile(&mock, &mc_token()).unwrap_err();
        assert_eq!(err.kind, AuthErrorKind::NotEntitled);
        assert!(err.detail.contains("没能确认"));
    }

    #[test]
    fn xsts_error_code_is_translated() {
        let mock = MockHttp::new(vec![HttpResponse {
            status: 401,
            body: r#"{"Identity":"0","XErr":2148916233,"Message":"","Redirect":"https://start.ui.xboxlive.com/CreateAccount"}"#
                .to_string(),
        }]);
        let err = authorize(
            &mock,
            &XboxTokens {
                token: "xbl".to_string(),
                user_hash: "uhs".to_string(),
            },
        )
        .unwrap_err();
        assert_eq!(err.kind, AuthErrorKind::NoXboxProfile);
        assert!(err.detail.contains("Xbox"));
    }

    #[test]
    fn xsts_region_and_child_codes_are_distinct() {
        for (code, expected) in [
            (2148916235i64, AuthErrorKind::NoXboxRegion),
            (2148916238, AuthErrorKind::ChildAccount),
        ] {
            let body = format!(r#"{{"XErr":{}}}"#, code);
            let mock = MockHttp::new(vec![HttpResponse { status: 401, body }]);
            let err = authorize(
                &mock,
                &XboxTokens {
                    token: "xbl".to_string(),
                    user_hash: "uhs".to_string(),
                },
            )
            .unwrap_err();
            assert_eq!(err.kind, expected);
        }
    }

    #[test]
    fn xsts_error_without_json_falls_back_to_http() {
        let mock = MockHttp::new(vec![HttpResponse {
            status: 500,
            body: "boom".to_string(),
        }]);
        let err = authorize(
            &mock,
            &XboxTokens {
                token: "xbl".to_string(),
                user_hash: "uhs".to_string(),
            },
        )
        .unwrap_err();
        assert_eq!(err.kind, AuthErrorKind::Http);
    }
}
