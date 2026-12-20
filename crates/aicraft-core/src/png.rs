//! 最小 PNG 解码器。
//!
//! 只为皮肤服务：Minecraft 的皮肤是 64×64 或 64×32 的 PNG，8 位通道、
//! 非隔行。把 PNG 规范做全（隔行、16 位通道、各种滤波组合）等于在这项目里
//! 再写一个图像库，而这里只有一个用途。遇到不支持的形状就明确报错，
//! 让调用方回退到「没有头像」，而不是猜着画出一张花屏。

use crate::natives::deflate;

/// 单边像素上限。
///
/// 这里只服务皮肤与披风：原版是 64×64，高清皮肤见过 512×512，再大就不是
/// 一张皮肤了。图是别人给的，宽高又写在 PNG 头里、解开之前就得按它算缓冲区，
/// 不设个上限的话一个写着 60000×60000 的头就能把进程顶穿。
const MAX_SIDE: usize = 1024;

/// 解出来的图片：RGBA8，行优先。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

impl Image {
    /// 取某个像素；越界返回全透明。
    pub fn pixel(&self, x: usize, y: usize) -> [u8; 4] {
        if x >= self.width || y >= self.height {
            return [0, 0, 0, 0];
        }
        let i = (y * self.width + x) * 4;
        [
            self.rgba[i],
            self.rgba[i + 1],
            self.rgba[i + 2],
            self.rgba[i + 3],
        ]
    }
}

/// 往 `out` 里追加一个 PNG 数据块（长度 + 类型 + 内容 + CRC 占位）。
///
/// 只给测试用：皮肤那两处用例都要现造一张合法的 PNG，而造块这件事
/// 跟解码器是一对 —— 解码器改了，造块的写法也得跟着对，放在同一个文件里
/// 才不会一边改完另一边忘了。
///
/// CRC 一律写 0：这里的解码器不验它，写真的反而要多算一遍。
#[cfg(test)]
pub fn push_chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    out.extend_from_slice(&[0, 0, 0, 0]);
}

/// 解码一张 PNG。
pub fn decode(data: &[u8]) -> Result<Image, String> {
    if data.len() < 8 || &data[..8] != b"\x89PNG\r\n\x1a\n" {
        return Err("这不是有效的 PNG".to_string());
    }

    let mut pos = 8usize;
    let mut width = 0usize;
    let mut height = 0usize;
    let mut depth = 0u8;
    let mut color_type = 0u8;
    let mut saw_header = false;
    let mut palette: Vec<[u8; 4]> = Vec::new();
    let mut idat: Vec<u8> = Vec::new();

    while pos + 8 <= data.len() {
        let length = be32(&data[pos..pos + 4]) as usize;
        let kind = &data[pos + 4..pos + 8];
        let body_start = pos + 8;
        let body_end = body_start.checked_add(length).ok_or("PNG 数据块长度溢出")?;
        if body_end + 4 > data.len() {
            return Err("PNG 数据不完整（已被截断）".to_string());
        }
        let body = &data[body_start..body_end];

        match kind {
            b"IHDR" => {
                if body.len() < 13 {
                    return Err("PNG 文件头长度不正确".to_string());
                }
                width = be32(&body[0..4]) as usize;
                height = be32(&body[4..8]) as usize;
                depth = body[8];
                color_type = body[9];
                if body[10] != 0 || body[11] != 0 {
                    return Err("PNG 使用了不支持的压缩或滤波方式".to_string());
                }
                if body[12] != 0 {
                    return Err("不支持隔行扫描的 PNG".to_string());
                }
                saw_header = true;
            }
            b"PLTE" => {
                palette = body.chunks(3).map(|c| [c[0], c[1], c[2], 255]).collect();
            }
            b"tRNS" => {
                // 只有调色板图用得上的透明表：给前面几项补 alpha
                for (i, alpha) in body.iter().enumerate() {
                    if let Some(entry) = palette.get_mut(i) {
                        entry[3] = *alpha;
                    }
                }
            }
            b"IDAT" => idat.extend_from_slice(body),
            b"IEND" => break,
            _ => {}
        }

        pos = body_end + 4;
    }

    if !saw_header {
        return Err("PNG 缺少文件头".to_string());
    }
    if width == 0 || height == 0 {
        return Err("PNG 尺寸为 0".to_string());
    }
    if width > MAX_SIDE || height > MAX_SIDE {
        return Err(format!(
            "该图片为 {}×{}，超过 {} 像素的边长上限",
            width, height, MAX_SIDE
        ));
    }
    if depth != 8 {
        return Err(format!("仅支持 8 位通道的 PNG（当前为 {} 位）", depth));
    }

    let channels = match color_type {
        0 => 1, // 灰度
        2 => 3, // RGB
        3 => 1, // 调色板，一个字节是索引
        4 => 2, // 灰度 + alpha
        6 => 4, // RGBA
        other => return Err(format!("不支持的 PNG 颜色类型：{}", other)),
    };
    if color_type == 3 && palette.is_empty() {
        return Err("调色板 PNG 缺少调色板数据".to_string());
    }

    let need_raw = (width * channels + 1) * height;
    let raw = zlib_inflate(&idat, need_raw)?;
    let stride = width * channels;
    let need = (stride + 1) * height;
    if raw.len() < need {
        return Err("PNG 像素数据不完整".to_string());
    }

    let mut pixels = unfilter(&raw, height, stride, channels)?;

    // 统一成 RGBA
    let mut rgba = Vec::with_capacity(width * height * 4);
    for y in 0..height {
        for x in 0..width {
            let i = y * stride + x * channels;
            let px = match color_type {
                0 => [pixels[i], pixels[i], pixels[i], 255],
                2 => [pixels[i], pixels[i + 1], pixels[i + 2], 255],
                3 => {
                    let index = pixels[i] as usize;
                    palette.get(index).copied().unwrap_or([0, 0, 0, 0])
                }
                4 => {
                    let v = pixels[i];
                    [v, v, v, pixels[i + 1]]
                }
                _ => [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]],
            };
            rgba.extend_from_slice(&px);
        }
    }
    pixels.clear();

    Ok(Image {
        width,
        height,
        rgba,
    })
}

/// 去掉每行开头的滤波字节，把数据摊平成连续的像素。
fn unfilter(raw: &[u8], height: usize, stride: usize, channels: usize) -> Result<Vec<u8>, String> {
    let mut out = vec![0u8; height * stride];
    for y in 0..height {
        let src = y * (stride + 1);
        let filter = raw[src];
        let line = &raw[src + 1..src + 1 + stride];
        for x in 0..stride {
            let a = if x >= channels {
                out[y * stride + x - channels]
            } else {
                0
            };
            let b = if y > 0 { out[(y - 1) * stride + x] } else { 0 };
            let c = if y > 0 && x >= channels {
                out[(y - 1) * stride + x - channels]
            } else {
                0
            };
            let value = match filter {
                0 => line[x],
                1 => line[x].wrapping_add(a),
                2 => line[x].wrapping_add(b),
                3 => line[x].wrapping_add(((a as u16 + b as u16) / 2) as u8),
                4 => line[x].wrapping_add(paeth(a, b, c)),
                other => return Err(format!("无法识别的 PNG 行滤波：{}", other)),
            };
            out[y * stride + x] = value;
        }
    }
    Ok(out)
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = a as i16 + b as i16 - c as i16;
    let pa = (p - a as i16).abs();
    let pb = (p - b as i16).abs();
    let pc = (p - c as i16).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

/// zlib 包一层的 deflate：前两个字节是头和校验位，末尾 4 字节是 adler32。
/// 我们的 inflate 读到最后一个块就停，尾部校验不读也没关系。
fn zlib_inflate(data: &[u8], expected: usize) -> Result<Vec<u8>, String> {
    if data.len() < 6 {
        return Err("PNG 压缩数据过短".to_string());
    }
    let cmf = data[0];
    let flg = data[1];
    if (cmf as u16 * 256 + flg as u16) % 31 != 0 {
        return Err("PNG 的 zlib 头已损坏".to_string());
    }
    if cmf & 0x0f != 8 {
        return Err("PNG 使用了不支持的压缩方法".to_string());
    }
    // `expected` 是照图头算出来的，图头不可信：解出来的东西再多也不能超过它。
    deflate::inflate_within(&data[2..], expected, expected as u64)
        .map_err(|e| format!("解压 PNG 失败：{}", e))
}

fn be32(bytes: &[u8]) -> u32 {
    u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 只有一张头、没有像素数据的 PNG。
    ///
    /// 宽高是图自己写的，解开像素之前就得拿它算缓冲区，所以这里要能在
    /// 读完头的那一刻就拒掉，不必等到真有数据。
    fn header_only(width: u32, height: u32) -> Vec<u8> {
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8 位、RGBA、非隔行
        let mut out = Vec::new();
        out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        push_chunk(&mut out, b"IHDR", &ihdr);
        push_chunk(&mut out, b"IEND", &[]);
        out
    }

    #[test]
    fn a_skin_sized_image_is_accepted() {
        let err = decode(&header_only(64, 64)).unwrap_err();
        // 这里没有像素数据，所以停在「不完整」上是预期的；重点是没停在尺寸上
        assert!(
            !err.contains("边长上限"),
            "64×64 不该被判成太大：{}",
            err
        );
    }

    #[test]
    fn an_image_that_claims_an_absurd_size_is_refused() {
        let err = decode(&header_only(60_000, 60_000)).unwrap_err();
        assert!(err.contains("边长上限"), "实际是：{}", err);
    }
}
