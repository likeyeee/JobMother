//! Static city site lookup (subdomain and city ID) for 58同城.

use std::collections::HashMap;
use std::sync::LazyLock;

use thiserror::Error;

use crate::job51_areas::short_name;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[error("{0}")]
pub struct AreaError(pub String);

/// Province -> space-separated `<city>=<58 subdomain>:<58 city ID>`.
pub const SITES: &[(&str, &str)] = &[
    ("北京", "北京=bj:1"),
    ("上海", "上海=sh:2"),
    ("天津", "天津=tj:18"),
    ("重庆", "重庆=cq:37"),
    ("黑龙江", "哈尔滨=hrb:202 齐齐哈尔=qqhr:5853 牡丹江=mdj:3489 佳木斯=jms:6776 绥化=suihua:6718 黑河=heihe:9862 伊春=yich:9773 大庆=dq:375 七台河=qth:9848 鸡西=jixi:7289 鹤岗=hegang:9061 双鸭山=sys:9837 大兴安岭地区=dxal:9878"),
    ("吉林", "长春=cc:319 吉林=jl:700 四平=sp:10171 通化=th:10159 白城=bc:5918 辽源=liaoyuan:2501 松原=songyuan:2315 白山=baishan:10179 延边朝鲜族自治州=yanbian:3184"),
    ("辽宁", "沈阳=sy:188 大连=dl:147 鞍山=as:523 抚顺=fushun:5722 本溪=benxi:5845 丹东=dandong:3445 锦州=jinzhou:2354 营口=yk:5898 阜新=fx:10097 辽阳=liaoyang:2038 铁岭=tl:6729 朝阳=cy:10106 盘锦=pj:2041 葫芦岛=hld:10088"),
    ("内蒙古", "呼和浩特=hu:811 包头=bt:801 乌海=wuhai:2404 通辽=tongliao:10015 赤峰=chifeng:6700 鄂尔多斯=erds:2037 呼伦贝尔=hlbe:10039 巴彦淖尔=bycem:10070 乌兰察布=wlcb:9993 锡林郭勒盟=xl:2408 兴安盟=xam:9976 阿拉善盟=alsm:10083"),
    ("河北", "石家庄=sjz:241 保定=bd:424 张家口=zjk:3328 承德=chengde:6760 唐山=ts:276 廊坊=lf:772 沧州=cangzhou:652 衡水=hs:993 邢台=xt:751 邯郸=hd:572 秦皇岛=qhd:1078"),
    ("山西", "太原=ty:740 大同=dt:6964 阳泉=yq:8760 晋中=jz:8854 长治=changzhi:6921 晋城=jincheng:3350 临汾=linfen:5669 运城=yuncheng:5653 朔州=shuozhou:9871 忻州=xinzhou:3453 吕梁=lvliang:3222"),
    ("陕西", "西安=xa:483 咸阳=xianyang:7453 延安=yanan:8973 榆林=yl:5942 渭南=wn:5733 商洛=sl:9854 安康=ankang:3157 汉中=hanzhong:3163 宝鸡=baoji:2044 铜川=tc:9832"),
    ("山东", "济南=jn:265 青岛=qd:122 淄博=zb:385 德州=dz:728 烟台=yt:228 潍坊=wf:362 济宁=jining:450 泰安=ta:686 临沂=linyi:505 菏泽=heze:5632 滨州=bz:944 东营=dy:623 威海=weihai:518 枣庄=zaozhuang:961 日照=rizhao:3177 聊城=lc:882"),
    ("新疆", "乌鲁木齐=xj:984 克拉玛依=klmy:2042 昌吉回族自治州=changji:8582 巴音郭楞蒙古自治州=bygl:9530 博尔塔拉蒙古自治州=betl:9529 伊犁哈萨克自治州=yili:9472 吐鲁番=tlf:9475 哈密=hami:7452 阿克苏地区=aks:9499 克孜勒苏柯尔克孜自治州=kzls:9519 喀什地区=ks:9326 和田地区=ht:9489 塔城地区=tac:18845 阿勒泰地区=alt:18837 石河子=shz:9551 阿拉尔=ale:9539 图木舒克=tmsk:9559 五家渠=wjq:9562"),
    ("西藏", "拉萨=lasa:2055 日喀则=rkz:9615 昌都=changdu:9648 林芝=linzhi:9646 山南=sn:9576 那曲=nq:9618 阿里地区=al:9678"),
    ("青海", "西宁=xn:2052 海东=haidong:9909 海北藏族自治州=haibei:9917 黄南藏族自治州=huangnan:9896 海南藏族自治州=hainan:10574 果洛藏族自治州=guoluo:9936 玉树藏族自治州=ys:9888 海西蒙古族藏族自治州=hx:9902"),
    ("甘肃", "兰州=lz:952 定西=dx:10322 平凉=pl:7154 庆阳=qingyang:10475 武威=wuwei:10448 金昌=jinchang:7428 张掖=zhangye:10454 酒泉=jq:10387 天水=tianshui:8601 白银=by:10304 陇南=ln:10415 嘉峪关=jyg:10362 临夏回族自治州=linxia:7112 甘南藏族自治州=gn:10343"),
    ("宁夏", "银川=yinchuan:2054 石嘴山=szs:9971 吴忠=wuzhong:9962 固原=guyuan:2421 中卫=zw:9951"),
    ("河南", "郑州=zz:342 安阳=ay:1096 新乡=xx:1016 许昌=xc:977 平顶山=pds:1005 信阳=xy:8694 南阳=ny:592 开封=kaifeng:2342 洛阳=luoyang:556 商丘=sq:1029 焦作=jiaozuo:3266 鹤壁=hb:2344 濮阳=puyang:2346 周口=zk:933 漯河=luohe:2347 驻马店=zmd:1067 三门峡=smx:9317 济源=jiyuan:9918"),
    ("江苏", "南京=nj:172 无锡=wx:93 镇江=zj:645 苏州=su:5 南通=nt:394 扬州=yz:637 盐城=yancheng:613 徐州=xz:471 淮安=ha:968 连云港=lyg:2049 常州=cz:463 泰州=taizhou:693 宿迁=suqian:2350"),
    ("湖北", "武汉=wh:158 襄阳=xf:891 鄂州=ez:9709 孝感=xiaogan:3434 黄冈=hg:2299 黄石=hshi:1734 咸宁=xianning:9617 荆州=jingzhou:3479 宜昌=yc:858 十堰=shiyan:2032 随州=suizhou:9656 荆门=jingmen:2296 恩施土家族苗族自治州=es:2302 仙桃=xiantao:9736 潜江=qianjiang:9669 天门=tm:9517 神农架=snj:9605"),
    ("浙江", "杭州=hz:79 湖州=huzhou:831 嘉兴=jx:497 宁波=nb:135 绍兴=sx:355 台州=tz:403 温州=wz:330 丽水=lishui:7921 金华=jh:531 衢州=quzhou:6793 舟山=zhoushan:8481"),
    ("安徽", "合肥=hf:837 蚌埠=bengbu:3470 芜湖=wuhu:2045 淮南=hn:2319 马鞍山=mas:2039 安庆=anqing:3251 宿州=suzhou:3359 阜阳=fy:2325 亳州=bozhou:2329 滁州=chuzhou:10266 淮北=huaibei:9357 铜陵=tongling:10285 宣城=xuancheng:5633 六安=la:2328 池州=chizhou:10260 黄山=huangshan:2323"),
    ("福建", "福州=fz:304 厦门=xm:606 宁德=nd:7951 莆田=pt:2429 泉州=qz:291 漳州=zhangzhou:710 龙岩=ly:6752 三明=sm:2048 南平=np:10291"),
    ("江西", "南昌=nc:669 九江=jj:2247 上饶=sr:10120 抚州=fuzhou:10134 宜春=yichun:5709 吉安=ja:2364 赣州=ganzhou:2363 景德镇=jdz:2360 萍乡=px:2248 新余=xinyu:10115 鹰潭=yingtan:3209"),
    ("湖南", "长沙=cs:414 湘潭=xiangtan:2047 株洲=zhuzhou:1086 衡阳=hy:914 郴州=chenzhou:5695 常德=changde:872 益阳=yiyang:10198 娄底=ld:9481 邵阳=shaoyang:2303 岳阳=yy:821 张家界=zjj:6788 怀化=hh:5756 永州=yongzhou:2307 湘西土家族苗族自治州=xiangxi:10219"),
    ("贵州", "贵阳=gy:2015 遵义=zunyi:7620 安顺=anshun:7468 铜仁=tr:10417 毕节=bijie:10564 六盘水=lps:10506 黔东南苗族侗族自治州=qdn:9363 黔南布依族苗族自治州=qn:10492 黔西南布依族苗族自治州=qxn:10434"),
    ("四川", "成都=cd:102 攀枝花=panzhihua:2371 自贡=zg:6745 绵阳=mianyang:1057 南充=nanchong:2378 达州=dazhou:9799 遂宁=suining:9688 广安=ga:2381 巴中=bazhong:9811 泸州=luzhou:2372 宜宾=yb:2380 内江=scnj:5928 资阳=zy:6803 乐山=ls:3237 眉山=ms:9704 雅安=ya:9687 德阳=deyang:2373 广元=guangyuan:9749 阿坝藏族羌族自治州=ab:9817 凉山彝族自治州=liangshan:9717 甘孜藏族自治州=ganzi:9764"),
    ("广东", "广州=gz:3 韶关=sg:2192 惠州=huizhou:722 梅州=mz:9389 汕头=st:783 深圳=sz:4 珠海=zh:910 佛山=fs:222 肇庆=zq:901 湛江=zhanjiang:791 江门=jm:629 河源=heyuan:10467 清远=qingyuan:7303 云浮=yf:10485 潮州=chaozhou:10461 东莞=dg:413 中山=zs:771 阳江=yj:2284 揭阳=jy:927 茂名=mm:679 汕尾=sw:9449"),
    ("云南", "昆明=km:541 曲靖=qj:2389 保山=bs:2390 玉溪=yx:2040 普洱=pe:9444 昭通=zt:9409 临沧=lincang:9422 丽江=lj:2392 西双版纳傣族自治州=bn:2397 文山壮族苗族自治州=ws:2395 红河哈尼族彝族自治州=honghe:2394 德宏傣族景颇族自治州=dh:9437 怒江傈僳族自治州=nujiang:9462 迪庆藏族自治州=diqing:9432 大理白族自治州=dali:2398 楚雄彝族自治州=cx:2393"),
    ("广西", "南宁=nn:845 崇左=chongzuo:10524 柳州=liuzhou:7133 来宾=lb:10552 桂林=gl:1039 梧州=wuzhou:2046 贺州=hezhou:10549 贵港=gg:6770 玉林=yulin:2337 百色=baise:10513 钦州=qinzhou:2335 河池=hc:2340 北海=bh:10536 防城港=fcg:10539"),
    ("海南", "海口=haikou:2053 三亚=sanya:2422 三沙=sansha:13722 儋州=danzhou:10394 五指山=wzs:9952 琼海=qh:10136 文昌=wenchang:9984 万宁=wanning:10022 东方=df:10250 定安=da:10303 屯昌=tunchang:10044 澄迈=cm:10331 白沙黎族自治县=baish:10380 陵水黎族自治县=lingshui:10184 保亭黎族苗族自治县=baoting:10367 琼中黎族苗族自治县=qiongzhong:10064"),
    ("香港", "香港=hk:2050"),
    ("澳门", "澳门=am:9399"),
    ("台湾", "台湾=tw:2051"),
];

pub static CITY_SITES: LazyLock<HashMap<&'static str, (&'static str, &'static str)>> =
    LazyLock::new(|| {
        let mut map = HashMap::new();
        for &(_, items) in SITES {
            for item in items.split_whitespace() {
                if let Some((city, site)) = item.split_once('=') {
                    if let Some((subdomain, city_id)) = site.split_once(':') {
                        map.insert(city, (subdomain, city_id));
                    }
                }
            }
        }
        map
    });

/// Return `(subdomain, city_id)` for a Kura city; never guesses and rejects 全国.
pub fn resolve_city(city: &str) -> Result<(&'static str, &'static str), AreaError> {
    let city = city.trim();
    if city.is_empty() || city == "全国" {
        return Err(AreaError(
            "58同城按城市分站搜索，不支持“全国”，请在任务工作台选择具体城市".to_string(),
        ));
    }
    if let Some(&site) = CITY_SITES.get(city) {
        return Ok(site);
    }
    let key = short_name(city);
    let matches: Vec<(&'static str, &'static str)> = CITY_SITES
        .iter()
        .filter(|(name, _)| short_name(name) == key)
        .map(|(_, &site)| site)
        .collect();
    if matches.len() != 1 {
        return Err(AreaError(format!(
            "58同城没有“{city}”的城市站点，请在任务工作台换一个城市，未开始搜索"
        )));
    }
    Ok(matches[0])
}