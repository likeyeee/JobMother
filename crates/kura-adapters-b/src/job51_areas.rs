//! Resolve a Kura city to 51job's 6-digit `jobArea` code using the site's CDN dictionary.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const AREA_URL: &str = "https://js.51jobcdn.com/in/js/2023/dd/dd_area_translation.json";

/// Mirror of `desktop/renderer/data/regions.json` (province -> space-separated cities).
/// Kura stores only the city; the province breaks ties between same-named 51job areas.
pub const KURA_REGIONS: &[(&str, &str)] = &[
    ("北京", "北京"),
    ("上海", "上海"),
    ("天津", "天津"),
    ("重庆", "重庆"),
    ("黑龙江", "哈尔滨 齐齐哈尔 牡丹江 佳木斯 绥化 黑河 伊春 大庆 七台河 鸡西 鹤岗 双鸭山 大兴安岭地区"),
    ("吉林", "长春 吉林 四平 通化 白城 辽源 松原 白山 延边朝鲜族自治州"),
    ("辽宁", "沈阳 大连 鞍山 抚顺 本溪 丹东 锦州 营口 阜新 辽阳 铁岭 朝阳 盘锦 葫芦岛"),
    ("内蒙古", "呼和浩特 包头 乌海 通辽 赤峰 鄂尔多斯 呼伦贝尔 巴彦淖尔 乌兰察布 锡林郭勒盟 兴安盟 阿拉善盟"),
    ("河北", "石家庄 保定 张家口 承德 唐山 廊坊 沧州 衡水 邢台 邯郸 秦皇岛"),
    ("山西", "太原 大同 阳泉 晋中 长治 晋城 临汾 运城 朔州 忻州 吕梁"),
    ("陕西", "西安 咸阳 延安 榆林 渭南 商洛 安康 汉中 宝鸡 铜川"),
    ("山东", "济南 青岛 淄博 德州 烟台 潍坊 济宁 泰安 临沂 菏泽 滨州 东营 威海 枣庄 日照 聊城"),
    (
        "新疆",
        "乌鲁木齐 克拉玛依 昌吉回族自治州 巴音郭楞蒙古自治州 博尔塔拉蒙古自治州 伊犁哈萨克自治州 \
         吐鲁番 哈密 阿克苏地区 克孜勒苏柯尔克孜自治州 喀什地区 和田地区 塔城地区 阿勒泰地区 石河子 阿拉尔 \
         图木舒克 五家渠 铁门关 北屯市 可克达拉市 昆玉市 双河市 新星市 胡杨河市 白杨市",
    ),
    ("西藏", "拉萨 日喀则 昌都 林芝 山南 那曲 阿里地区"),
    ("青海", "西宁 海东 海北藏族自治州 黄南藏族自治州 海南藏族自治州 果洛藏族自治州 玉树藏族自治州 海西蒙古族藏族自治州"),
    ("甘肃", "兰州 定西 平凉 庆阳 武威 金昌 张掖 酒泉 天水 白银 陇南 嘉峪关 临夏回族自治州 甘南藏族自治州"),
    ("宁夏", "银川 石嘴山 吴忠 固原 中卫"),
    ("河南", "郑州 安阳 新乡 许昌 平顶山 信阳 南阳 开封 洛阳 商丘 焦作 鹤壁 濮阳 周口 漯河 驻马店 三门峡 济源"),
    ("江苏", "南京 无锡 镇江 苏州 南通 扬州 盐城 徐州 淮安 连云港 常州 泰州 宿迁"),
    ("湖北", "武汉 襄阳 鄂州 孝感 黄冈 黄石 咸宁 荆州 宜昌 十堰 随州 荆门 恩施土家族苗族自治州 仙桃 潜江 天门 神农架"),
    ("浙江", "杭州 湖州 嘉兴 宁波 绍兴 台州 温州 丽水 金华 衢州 舟山"),
    ("安徽", "合肥 蚌埠 芜湖 淮南 马鞍山 安庆 宿州 阜阳 亳州 滁州 淮北 铜陵 宣城 六安 池州 黄山"),
    ("福建", "福州 厦门 宁德 莆田 泉州 漳州 龙岩 三明 南平"),
    ("江西", "南昌 九江 上饶 抚州 宜春 吉安 赣州 景德镇 萍乡 新余 鹰潭"),
    ("湖南", "长沙 湘潭 株洲 衡阳 郴州 常德 益阳 娄底 邵阳 岳阳 张家界 怀化 永州 湘西土家族苗族自治州"),
    ("贵州", "贵阳 遵义 安顺 铜仁 毕节 六盘水 黔东南苗族侗族自治州 黔南布依族苗族自治州 黔西南布依族苗族自治州"),
    (
        "四川",
        "成都 攀枝花 自贡 绵阳 南充 达州 遂宁 广安 巴中 泸州 宜宾 内江 资阳 乐山 眉山 雅安 德阳 广元 \
         阿坝藏族羌族自治州 凉山彝族自治州 甘孜藏族自治州",
    ),
    ("广东", "广州 韶关 惠州 梅州 汕头 深圳 珠海 佛山 肇庆 湛江 江门 河源 清远 云浮 潮州 东莞 中山 阳江 揭阳 茂名 汕尾 东沙群岛"),
    (
        "云南",
        "昆明 曲靖 保山 玉溪 普洱 昭通 临沧 丽江 西双版纳傣族自治州 文山壮族苗族自治州 红河哈尼族彝族自治州 \
         德宏傣族景颇族自治州 怒江傈僳族自治州 迪庆藏族自治州 大理白族自治州 楚雄彝族自治州",
    ),
    ("广西", "南宁 崇左 柳州 来宾 桂林 梧州 贺州 贵港 玉林 百色 钦州 河池 北海 防城港"),
    (
        "海南",
        "海口 三亚 三沙 儋州 五指山 琼海 文昌 万宁 东方 定安 屯昌 澄迈 临高 白沙黎族自治县 昌江黎族自治县 \
         乐东黎族自治县 陵水黎族自治县 保亭黎族苗族自治县 琼中黎族自治县",
    ),
    ("香港", "香港"),
    ("澳门", "澳门"),
    ("台湾", "台湾"),
];

pub static CITY_PROVINCES: LazyLock<HashMap<&'static str, &'static str>> = LazyLock::new(|| {
    let mut map = HashMap::new();
    for &(province, cities) in KURA_REGIONS {
        for city in cities.split_whitespace() {
            map.insert(city, province);
        }
    }
    map
});

/// Administrative suffixes sorted longest-first for stable stripping.
pub const SUFFIXES: &[&str] = &[
    "朝鲜族自治州",
    "土家族苗族自治州",
    "苗族侗族自治州",
    "布依族苗族自治州",
    "蒙古族藏族自治州",
    "藏族羌族自治州",
    "哈尼族彝族自治州",
    "傣族景颇族自治州",
    "壮族苗族自治州",
    "傈僳族自治州",
    "藏族自治州",
    "回族自治州",
    "蒙古自治州",
    "哈萨克自治州",
    "柯尔克孜自治州",
    "彝族自治州",
    "傣族自治州",
    "白族自治州",
    "黎族苗族自治县",
    "黎族自治县",
    "自治州",
    "自治县",
    "地区",
    "林区",
    "盟",
    "市",
];

#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[error("{0}")]
pub struct AreaError(pub String);

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct AreaEntry {
    pub code: String,
    pub value: String,
    #[serde(rename = "codeType", default)]
    pub code_type: String,
    #[serde(rename = "parentProvinceCode", default)]
    pub parent_province_code: String,
    #[serde(rename = "parentCityCode", default)]
    pub parent_city_code: String,
    #[serde(rename = "childCities", default)]
    pub child_cities: usize,
}

/// Start (once per document) and poll a fetch of the public CDN dictionary.
pub fn start_area_fetch_script() -> String {
    let url_json = serde_json::to_string(AREA_URL).expect("static URL");
    r#"body => {
  const key = Symbol.for('kura.job51.areas');
  if (!window[key]) {
    const state = {status: 'pending', error: '', rows: []};
    window[key] = state;
    fetch(__URL__, {credentials: 'omit'})
      .then(response => { if (!response.ok) throw Error('HTTP ' + response.status); return response.json(); })
      .then(list => {
        if (!Array.isArray(list) || list.length > 20000) throw Error('地区字典格式异常');
        state.rows = list.filter(e => e && typeof e.code === 'string' && typeof e.value === 'string')
          .map(e => ({code: e.code, value: e.value.trim(), codeType: String(e.codeType ?? ''),
            parentProvinceCode: String(e.parentProvinceCode ?? ''), parentCityCode: String(e.parentCityCode ?? ''),
            childCities: Array.isArray(e.childCityCodeList) ? e.childCityCodeList.length : 0}));
        state.status = 'ok';
      })
      .catch(error => { state.status = 'error'; state.error = String(error?.message || error).slice(0, 200); });
  }
  const state = window[key];
  return {status: state.status, error: state.error};
}"#
    .replace("__URL__", &url_json)
}

const READ_AREAS_TEMPLATE: &str = r#"body => {
  const state = window[Symbol.for('kura.job51.areas')];
  if (!state || state.status !== 'ok') return null;
  const names = __NAMES__, suffixes = __SUFFIXES__;
  const short = value => {
    for (const suffix of suffixes)
      if (value.endsWith(suffix) && value.length - suffix.length >= 2) return value.slice(0, -suffix.length);
    return value;
  };
  return state.rows.filter(e => e.codeType === '1' || names.includes(e.value) || names.includes(short(e.value)));
}"#;

pub fn short_name(name: &str) -> &str {
    let char_len = name.chars().count();
    for suffix in SUFFIXES {
        if let Some(stem) = name.strip_suffix(suffix) {
            let suffix_chars = suffix.chars().count();
            if char_len.saturating_sub(suffix_chars) >= 2 {
                return stem;
            }
        }
    }
    name
}

pub fn city_names(city: &str) -> Vec<String> {
    let mut out = Vec::with_capacity(3);
    for candidate in [city.to_string(), format!("{city}市"), short_name(city).to_string()] {
        if !out.contains(&candidate) {
            out.push(candidate);
        }
    }
    out
}

pub fn read_areas_script(city: &str) -> String {
    let names = serde_json::to_string(&city_names(city)).expect("city names JSON");
    let suffixes = serde_json::to_string(SUFFIXES).expect("suffixes JSON");
    READ_AREAS_TEMPLATE
        .replace("__NAMES__", &names)
        .replace("__SUFFIXES__", &suffixes)
}

fn strip_province_suffix(value: &str) -> &str {
    for suffix in ["壮族自治区", "回族自治区", "维吾尔自治区", "自治区", "特别行政区", "省", "市"] {
        if let Some(stem) = value.strip_suffix(suffix) {
            return stem;
        }
    }
    value
}

fn is_valid_six_digit_code(code: &str) -> bool {
    code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit()) && code != "000000"
}

/// Return `(jobArea code, 51job display name)`. Never guesses between same-named areas.
pub fn resolve_area(entries: &[AreaEntry], city: &str) -> Result<(String, String), AreaError> {
    let city = city.trim();
    if city.is_empty() || city == "全国" {
        return Err(AreaError(
            "前程无忧不支持“全国”搜索，请在任务工作台选择具体城市".to_string(),
        ));
    }

    let is_district = |e: &AreaEntry| !e.parent_city_code.is_empty() && e.parent_city_code != e.code;
    let is_eligible = |e: &AreaEntry| !is_district(e) && !(e.code_type == "1" && e.child_cities > 0);

    let province = CITY_PROVINCES.get(city).copied();
    let province_codes: HashSet<&str> = entries
        .iter()
        .filter(|e| {
            province.is_some()
                && e.code_type == "1"
                && strip_province_suffix(&e.value) == province.unwrap_or_default()
        })
        .map(|e| e.code.as_str())
        .collect();

    let in_province = |e: &AreaEntry| {
        province_codes.is_empty()
            || province_codes.contains(e.code.as_str())
            || province_codes.contains(e.parent_province_code.as_str())
    };

    let with_shi = format!("{city}市");
    let mut candidates: Vec<&AreaEntry> = entries
        .iter()
        .filter(|e| (e.value == city || e.value == with_shi) && is_eligible(e) && in_province(e))
        .collect();

    if candidates.is_empty() {
        let key = short_name(city);
        candidates = entries
            .iter()
            .filter(|e| is_eligible(e) && in_province(e) && short_name(&e.value) == key)
            .collect();
    }

    if candidates.len() != 1 {
        let reason = if candidates.is_empty() {
            "地区字典中没有这个城市"
        } else {
            "存在多个同名地区"
        };
        return Err(AreaError(format!(
            "前程无忧{reason}：{city}；请在任务工作台换成更明确的城市，未开始搜索"
        )));
    }

    let chosen = candidates[0];
    if !is_valid_six_digit_code(&chosen.code) {
        return Err(AreaError(format!("前程无忧地区编码无效：{city}")));
    }
    Ok((chosen.code.clone(), chosen.value.clone()))
}
