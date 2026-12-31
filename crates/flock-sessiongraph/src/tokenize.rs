//! Shared pre-tokenizer for the contentless unicode61 FTS tables and queries.
//! Keep document order and repeated occurrences for BM25 term frequency.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

const MAX_TOKEN_CHARS: usize = 128;
const MAX_QUERY_CHARS: usize = 4096;
const MAX_QUERY_TERMS: usize = 48;
const HASH_SUFFIX_CHARS: usize = 17; // `h` plus sixteen lowercase hex digits.

pub(crate) fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff
        | 0x20000..=0x2fa1f | 0x30000..=0x323af)
}

// Unicode 15.0 compatibility mappings projected onto the tokenizer alphabet.
// For Latin letters, NFKC followed by accent removal is equivalent to taking
// the base letters of NFKD. Keep case until after identifier splitting. Han
// compatibility forms map to their unified ideographs. Other scripts remain
// separators. No platform-specific normalization or additional crate required.
fn normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        append_normalized(&mut out, c);
    }
    out
}

// Also used to project highlights back onto the original characters.
pub(crate) fn append_normalized(out: &mut String, c: char) {
    match c {
        '\u{300}'..='\u{36f}' if out.as_bytes().last().is_some_and(u8::is_ascii_alphabetic) => {}
        '！'..='～' => out.push(char::from_u32(c as u32 - 0xfee0).unwrap()),
        '\u{3000}' | '\u{a0}' => out.push(' '),
        '\u{1d400}'..='\u{1d6a3}' if c.is_alphabetic() => {
            let index = ((c as u32 - 0x1d400) % 52) as u8;
            out.push(((if index < 26 { b'A' } else { b'a' }) + index % 26) as char);
        }
        '\u{1d7ce}'..='\u{1d7ff}' => out.push((b'0' + ((c as u32 - 0x1d7ce) % 10) as u8) as char),
        _ if c.is_ascii() => out.push(c),
        '\u{2f00}'..='\u{2fd5}' => {
            const HAN: &str = concat!(
                "一丨丶丿乙亅二亠人儿入八冂冖冫几凵刀力勹匕匚匸十卜卩厂厶又口囗土",
                "士夂夊夕大女子宀寸小尢尸屮山巛工己巾干幺广廴廾弋弓彐彡彳心戈戶手",
                "支攴文斗斤方无日曰月木欠止歹殳毋比毛氏气水火爪父爻爿片牙牛犬玄玉",
                "瓜瓦甘生用田疋疒癶白皮皿目矛矢石示禸禾穴立竹米糸缶网羊羽老而耒耳",
                "聿肉臣自至臼舌舛舟艮色艸虍虫血行衣襾見角言谷豆豕豸貝赤走足身車辛",
                "辰辵邑酉釆里金長門阜隶隹雨靑非面革韋韭音頁風飛食首香馬骨高髟鬥鬯",
                "鬲鬼魚鳥鹵鹿麥麻黃黍黑黹黽鼎鼓鼠鼻齊齒龍龜龠",
            );
            out.push(HAN.chars().nth(c as usize - 0x2f00).unwrap_or(c));
        }
        '\u{f900}'..='\u{faff}' => {
            const HAN: &str = concat!(
                "豈更車賈滑串句龜龜契金喇奈懶癩羅蘿螺裸邏樂洛烙珞落酪駱亂卵欄爛蘭",
                "鸞嵐濫藍襤拉臘蠟廊朗浪狼郎來冷勞擄櫓爐盧老蘆虜路露魯鷺碌祿綠菉錄",
                "鹿論壟弄籠聾牢磊賂雷壘屢樓淚漏累縷陋勒肋凜凌稜綾菱陵讀拏樂諾丹寧",
                "怒率異北磻便復不泌數索參塞省葉說殺辰沈拾若掠略亮兩凉梁糧良諒量勵",
                "呂女廬旅濾礪閭驪麗黎力曆歷轢年憐戀撚漣煉璉秊練聯輦蓮連鍊列劣咽烈",
                "裂說廉念捻殮簾獵令囹寧嶺怜玲瑩羚聆鈴零靈領例禮醴隸惡了僚寮尿料樂",
                "燎療蓼遼龍暈阮劉杻柳流溜琉留硫紐類六戮陸倫崙淪輪律慄栗率隆利吏履",
                "易李梨泥理痢罹裏裡里離匿溺吝燐璘藺隣鱗麟林淋臨立笠粒狀炙識什茶刺",
                "切度拓糖宅洞暴輻行降見廓兀嗀﨎﨏塚﨑晴﨓﨔凞猪益礼神祥福靖精羽﨟",
                "蘒﨡諸﨣﨤逸都﨧﨨﨩飯飼館鶴郞隷侮僧免勉勤卑喝嘆器塀墨層屮悔慨憎",
                "懲敏既暑梅海渚漢煮爫琢碑社祉祈祐祖祝禍禎穀突節練縉繁署者臭艹艹著",
                "褐視謁謹賓贈辶逸難響頻恵𤋮舘﩮﩯並况全侀充冀勇勺喝啕喙嗢塚墳奄奔",
                "婢嬨廒廙彩徭惘慎愈憎慠懲戴揄搜摒敖晴朗望杖歹殺流滛滋漢瀞煮瞧爵犯",
                "猪瑱甆画瘝瘟益盛直睊着磌窱節类絛練缾者荒華蝹襁覆視調諸請謁諾諭謹",
                "變贈輸遲醙鉶陼難靖韛響頋頻鬒龜𢡊𢡄𣏕㮝䀘䀹𥉉𥳐𧻓齃龎﫚﫛﫜﫝﫞﫟",
                "﫠﫡﫢﫣﫤﫥﫦﫧﫨﫩﫪﫫﫬﫭﫮﫯﫰﫱﫲﫳﫴﫵﫶﫷﫸﫹﫺﫻﫼﫽﫾﫿",
            );
            out.push(HAN.chars().nth(c as usize - 0xf900).unwrap_or(c));
        }
        '\u{2f800}'..='\u{2fa1f}' => {
            const HAN: &str = concat!(
                "丽丸乁𠄢你侮侻倂偺備僧像㒞𠘺免兔兤具𠔜㒹內再𠕋冗冤仌冬况𩇟凵刃㓟",
                "刻剆割剷㔕勇勉勤勺包匆北卉卑博即卽卿卿卿𠨬灰及叟𠭣叫叱吆咞吸呈周",
                "咢哶唐啓啣善善喙喫喳嗂圖嘆圗噑噴切壮城埴堍型堲報墬𡓤売壷夆多夢奢",
                "𡚨𡛪姬娛娧姘婦㛮㛼嬈嬾嬾𡧈寃寘寧寳𡬘寿将当尢㞁屠屮峀岍𡷤嵃𡷦嵮嵫",
                "嵼巡巢㠯巽帨帽幩㡢𢆃㡼庰庳庶廊𪎒廾𢌱𢌱舁弢弢㣇𣊸𦇚形彫㣣徚忍志忹",
                "悁㤺㤜悔𢛔惇慈慌慎慌慺憎憲憤憯懞懲懶成戛扝抱拔捐𢬌挽拼捨掃揤𢯱搢",
                "揅掩㨮摩摾撝摷㩬敏敬𣀊旣書晉㬙暑㬈㫤冒冕最暜肭䏙朗望朡杞杓𣏃㭉柺",
                "枅桒梅𣑭梎栟椔㮝楂榣槪檨𣚣櫛㰘次𣢧歔㱎歲殟殺殻𣪍𡴋𣫺汎𣲼沿泍汧洖",
                "派海流浩浸涅𣴞洴港湮㴳滋滇𣻑淹潮𣽞𣾎濆瀹瀞瀛㶖灊災灷炭𠔥煅𤉣熜𤎫",
                "爨爵牐𤘈犀犕𤜵𤠔獺王㺬玥㺸㺸瑇瑜瑱璅瓊㼛甤𤰶甾𤲒異𢆟瘐𤾡𤾸𥁄㿼䀈",
                "直𥃳𥃲𥄙𥄳眞真真睊䀹瞋䁆䂖𥐝硎碌磌䃣𥘦祖𥚚𥛅福秫䄯穀穊穏𥥼𥪧𥪧竮",
                "䈂𥮫篆築䈧𥲀糒䊠糨糣紀𥾆絣䌁緇縂繅䌴𦈨𦉇䍙𦋙罺𦌾羕翺者𦓚𦔣聠𦖨聰",
                "𣍟䏕育脃䐋脾媵𦞧𦞵𣎓𣎜舁舄辞䑫芑芋芝劳花芳芽苦𦬼若茝荣莭茣莽菧著",
                "荓菊菌菜𦰶𦵫𦳕䔫蓱蓳蔖𧏊蕤𦼬䕝䕡𦾱𧃒䕫虐虜虧虩蚩蚈蜎蛢蝹蜨蝫螆䗗",
                "蟡蠁䗹衠衣𧙧裗裞䘵裺㒻𧢮𧥦䚾䛇誠諭變豕𧲨貫賁贛起𧼯𠠄跋趼跰𠣞軔輸",
                "𨗒𨗭邔郱鄑𨜮鄛鈸鋗鋘鉼鏹鐕𨯺開䦕閷𨵷䧦雃嶲霣𩅅𩈚䩮䩶韠𩐊䪲𩒖頋頋",
                "頩𩖶飢䬳餩馧駂駾䯎𩬰鬒鱀鳽䳎䳭鵧𪃎䳸𪄅𪈎𪊑麻䵖黹黾鼅鼏鼖鼻𪘀𯨞𯨟",
            );
            out.push(HAN.chars().nth(c as usize - 0x2f800).unwrap_or(c));
        }
        _ if is_cjk(c) => out.push(c),
        _ => match compatibility_mapping(c) {
            Some(folded) => out.push_str(folded),
            None => out.push(c),
        },
    }
}

// Grouped by folded value from UnicodeData decomposition mappings, with
// additional Latin search equivalents (e.g. ß, æ, ø, ł). In dense blocks
// each slot is indexed by the scalar offset from the start of the range.
#[rustfmt::skip]
fn compatibility_mapping(c: char) -> Option<&'static str> {
    Some(match c {
        '\u{2150}'..='\u{217f}' => [
            "1 7", "1 9", "1 10", "1 3", "2 3", "1 5", "2 5", "3 5", "4 5", "1 6",
            "5 6", "1 8", "3 8", "5 8", "7 8", "1 ", "I", "II", "III", "IV",
            "V", "VI", "VII", "VIII", "IX", "X", "XI", "XII", "L", "C",
            "D", "M", "i", "ii", "iii", "iv", "v", "vi", "vii", "viii",
            "ix", "x", "xi", "xii", "l", "c", "d", "m",
        ][c as usize - 0x2150],
        '\u{2460}'..='\u{24e9}' => [
            "1", "2", "3", "4", "5", "6", "7", "8", "9", "10",
            "11", "12", "13", "14", "15", "16", "17", "18", "19", "20",
            " 1 ", " 2 ", " 3 ", " 4 ", " 5 ", " 6 ", " 7 ", " 8 ", " 9 ", " 10 ",
            " 11 ", " 12 ", " 13 ", " 14 ", " 15 ", " 16 ", " 17 ", " 18 ", " 19 ", " 20 ",
            "1.", "2.", "3.", "4.", "5.", "6.", "7.", "8.", "9.", "10.",
            "11.", "12.", "13.", "14.", "15.", "16.", "17.", "18.", "19.", "20.",
            " a ", " b ", " c ", " d ", " e ", " f ", " g ", " h ", " i ", " j ",
            " k ", " l ", " m ", " n ", " o ", " p ", " q ", " r ", " s ", " t ",
            " u ", " v ", " w ", " x ", " y ", " z ", "A", "B", "C", "D",
            "E", "F", "G", "H", "I", "J", "K", "L", "M", "N",
            "O", "P", "Q", "R", "S", "T", "U", "V", "W", "X",
            "Y", "Z", "a", "b", "c", "d", "e", "f", "g", "h",
            "i", "j", "k", "l", "m", "n", "o", "p", "q", "r",
            "s", "t", "u", "v", "w", "x", "y", "z",
        ][c as usize - 0x2460],
        '\u{3220}'..='\u{3247}' => [
            " 一 ", " 二 ", " 三 ", " 四 ", " 五 ", " 六 ", " 七 ", " 八 ", " 九 ", " 十 ",
            " 月 ", " 火 ", " 水 ", " 木 ", " 金 ", " 土 ", " 日 ", " 株 ", " 有 ", " 社 ",
            " 名 ", " 特 ", " 財 ", " 祝 ", " 労 ", " 代 ", " 呼 ", " 学 ", " 監 ", " 企 ",
            " 資 ", " 協 ", " 祭 ", " 休 ", " 自 ", " 至 ", "問", "幼", "文", "箏",
        ][c as usize - 0x3220],
        '\u{3251}'..='\u{325f}' => [
            "21", "22", "23", "24", "25", "26", "27", "28", "29", "30",
            "31", "32", "33", "34", "35",
        ][c as usize - 0x3251],
        '\u{3280}'..='\u{32b0}' => [
            "一", "二", "三", "四", "五", "六", "七", "八", "九", "十",
            "月", "火", "水", "木", "金", "土", "日", "株", "有", "社",
            "名", "特", "財", "祝", "労", "秘", "男", "女", "適", "優",
            "印", "注", "項", "休", "写", "正", "上", "中", "下", "左",
            "右", "医", "宗", "学", "監", "企", "資", "協", "夜",
        ][c as usize - 0x3280],
        '\u{32b1}'..='\u{32bf}' => [
            "36", "37", "38", "39", "40", "41", "42", "43", "44", "45",
            "46", "47", "48", "49", "50",
        ][c as usize - 0x32b1],
        '\u{32c0}'..='\u{32cb}' => [
            "1月", "2月", "3月", "4月", "5月", "6月", "7月", "8月", "9月", "10月",
            "11月", "12月",
        ][c as usize - 0x32c0],
        '\u{3358}'..='\u{33ff}' => [
            "0点", "1点", "2点", "3点", "4点", "5点", "6点", "7点", "8点", "9点",
            "10点", "11点", "12点", "13点", "14点", "15点", "16点", "17点", "18点", "19点",
            "20点", "21点", "22点", "23点", "24点", "hPa", "da", "AU", "bar", "oV",
            "pc", "dm", "dm2", "dm3", "IU", "平成", "昭和", "大正", "明治", "株式会社",
            "pA", "nA", " A", "mA", "kA", "KB", "MB", "GB", "cal", "kcal",
            "pF", "nF", " F", " g", "mg", "kg", "Hz", "kHz", "MHz", "GHz",
            "THz", " l", "ml", "dl", "kl", "fm", "nm", " m", "mm", "cm",
            "km", "mm2", "cm2", "m2", "km2", "mm3", "cm3", "m3", "km3", "m s",
            "m s2", "Pa", "kPa", "MPa", "GPa", "rad", "rad s", "rad s2", "ps", "ns",
            " s", "ms", "pV", "nV", " V", "mV", "kV", "MV", "pW", "nW",
            " W", "mW", "kW", "MW", "k ", "M ", "a.m.", "Bq", "cc", "cd",
            "C kg", "Co.", "dB", "Gy", "ha", "HP", "in", "KK", "KM", "kt",
            "lm", "ln", "log", "lx", "mb", "mil", "mol", "PH", "p.m.", "PPM",
            "PR", "sr", "Sv", "Wb", "V m", "A m", "1日", "2日", "3日", "4日",
            "5日", "6日", "7日", "8日", "9日", "10日", "11日", "12日", "13日", "14日",
            "15日", "16日", "17日", "18日", "19日", "20日", "21日", "22日", "23日", "24日",
            "25日", "26日", "27日", "28日", "29日", "30日", "31日", "gal",
        ][c as usize - 0x3358],
        '\u{1f100}'..='\u{1f14f}' => [
            "0.", "0 ", "1 ", "2 ", "3 ", "4 ", "5 ", "6 ", "7 ", "8 ",
            "9 ", " ", " ", " ", " ", " ", " A ", " B ", " C ", " D ",
            " E ", " F ", " G ", " H ", " I ", " J ", " K ", " L ", " M ", " N ",
            " O ", " P ", " Q ", " R ", " S ", " T ", " U ", " V ", " W ", " X ",
            " Y ", " Z ", " S ", "C", "R", "CD", "WZ", " ", "A", "B",
            "C", "D", "E", "F", "G", "H", "I", "J", "K", "L",
            "M", "N", "O", "P", "Q", "R", "S", "T", "U", "V",
            "W", "X", "Y", "Z", "HV", "MV", "SD", "SS", "PPV", "WC",
        ][c as usize - 0x1f100],
        '\u{1f210}'..='\u{1f23b}' => [
            "手", "字", "双", " ", "二", "多", "解", "天", "交", "映",
            "無", "料", "前", "後", "再", "新", "初", "終", "生", "販",
            "声", "吹", "演", "投", "捕", "一", "三", "遊", "左", "中",
            "右", "指", "走", "打", "禁", "空", "合", "満", "有", "月",
            "申", "割", "営", "配",
        ][c as usize - 0x1f210],
        '\u{1f240}'..='\u{1f248}' => [
            " 本 ", " 三 ", " 二 ", " 安 ", " 点 ", " 打 ", " 盗 ", " 勝 ", " 敗 ",
        ][c as usize - 0x1f240],
        '℃' => " C",
        '℉' => " F",
        'ŉ' => " n",
        '﹣' => "-",
        '․' | '﹒' => ".",
        '‥' | '︰' => "..",
        '…' | '︙' => "...",
        '⁰' | '₀' | '⓪' | '🯰' => "0",
        '↉' => "0 3",
        '¹' | '₁' | '🯱' => "1",
        '½' => "1 2",
        '¼' => "1 4",
        '²' | '₂' | '🯲' => "2",
        '³' | '₃' | '🯳' => "3",
        '¾' => "3 4",
        '⁴' | '₄' | '🯴' => "4",
        '⁵' | '₅' | '🯵' => "5",
        '⁶' | '₆' | '🯶' => "6",
        '⁷' | '₇' | '🯷' => "7",
        '⁸' | '₈' | '🯸' => "8",
        '⁹' | '₉' | '🯹' => "9",
        '︓' | '﹕' => ":",
        '⩴' => ":: ",
        'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' | 'Ā' | 'Ă' | 'Ą' | 'Ǎ' | 'Ǟ' | 'Ǡ'
        | 'Ǻ' | 'Ȁ' | 'Ȃ' | 'Ȧ' | 'ᴬ' | 'Ḁ' | 'Ạ' | 'Ả' | 'Ấ' | 'Ầ' | 'Ẩ' | 'Ẫ'
        | 'Ậ' | 'Ắ' | 'Ằ' | 'Ẳ' | 'Ẵ' | 'Ặ' | 'Å' => "A",
        'Æ' | 'Ǣ' | 'Ǽ' | 'ᴭ' => "Ae",
        'ᴮ' | 'Ḃ' | 'Ḅ' | 'Ḇ' | 'ℬ' => "B",
        'Ç' | 'Ć' | 'Ĉ' | 'Ċ' | 'Č' | 'Ḉ' | 'ℂ' | 'ℭ' | 'ꟲ' => "C",
        'Ð' | 'Ď' | 'Đ' | 'ᴰ' | 'Ḋ' | 'Ḍ' | 'Ḏ' | 'Ḑ' | 'Ḓ' | 'ⅅ' => "D",
        '🆐' => "DJ",
        'Ǆ' | 'Ǳ' => "DZ",
        'ǅ' | 'ǲ' => "Dz",
        'È' | 'É' | 'Ê' | 'Ë' | 'Ē' | 'Ĕ' | 'Ė' | 'Ę' | 'Ě' | 'Ȅ' | 'Ȇ' | 'Ȩ'
        | 'ᴱ' | 'Ḕ' | 'Ḗ' | 'Ḙ' | 'Ḛ' | 'Ḝ' | 'Ẹ' | 'Ẻ' | 'Ẽ' | 'Ế' | 'Ề' | 'Ể'
        | 'Ễ' | 'Ệ' | 'ℰ' => "E",
        'Ḟ' | 'ℱ' | 'ꟳ' => "F",
        '℻' => "FAX",
        'Ĝ' | 'Ğ' | 'Ġ' | 'Ģ' | 'Ǧ' | 'Ǵ' | 'ᴳ' | 'Ḡ' => "G",
        'Ĥ' | 'Ħ' | 'Ȟ' | 'ᴴ' | 'Ḣ' | 'Ḥ' | 'Ḧ' | 'Ḩ' | 'Ḫ' | 'ℋ' | 'ℌ' | 'ℍ'
        | 'ꟸ' => "H",
        '㋌' => "Hg",
        'Ì' | 'Í' | 'Î' | 'Ï' | 'Ĩ' | 'Ī' | 'Ĭ' | 'Į' | 'İ' | 'Ǐ' | 'Ȉ' | 'Ȋ'
        | 'ᴵ' | 'Ḭ' | 'Ḯ' | 'Ỉ' | 'Ị' | 'ℐ' | 'ℑ' => "I",
        'Ĳ' => "IJ",
        'Ĵ' | 'ᴶ' => "J",
        'Ķ' | 'Ǩ' | 'ᴷ' | 'Ḱ' | 'Ḳ' | 'Ḵ' | 'K' => "K",
        'Ĺ' | 'Ļ' | 'Ľ' | 'Ł' | 'ᴸ' | 'Ḷ' | 'Ḹ' | 'Ḻ' | 'Ḽ' | 'ℒ' => "L",
        'Ŀ' => "L ",
        'Ǉ' => "LJ",
        '㋏' => "LTD",
        'ǈ' => "Lj",
        'ᴹ' | 'Ḿ' | 'Ṁ' | 'Ṃ' | 'ℳ' => "M",
        '🅪' => "MC",
        '🅫' => "MD",
        '🅬' => "MR",
        'Ñ' | 'Ń' | 'Ņ' | 'Ň' | 'Ŋ' | 'Ǹ' | 'ᴺ' | 'Ṅ' | 'Ṇ' | 'Ṉ' | 'Ṋ' | 'ℕ' => "N",
        'Ǌ' => "NJ",
        'ǋ' => "Nj",
        '№' => "No",
        'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ø' | 'Ō' | 'Ŏ' | 'Ő' | 'Ơ' | 'Ǒ' | 'Ǫ'
        | 'Ǭ' | 'Ǿ' | 'Ȍ' | 'Ȏ' | 'Ȫ' | 'Ȭ' | 'Ȯ' | 'Ȱ' | 'ᴼ' | 'Ṍ' | 'Ṏ' | 'Ṑ'
        | 'Ṓ' | 'Ọ' | 'Ỏ' | 'Ố' | 'Ồ' | 'Ổ' | 'Ỗ' | 'Ộ' | 'Ớ' | 'Ờ' | 'Ở' | 'Ỡ'
        | 'Ợ' => "O",
        'Œ' => "Oe",
        'ᴾ' | 'Ṕ' | 'Ṗ' | 'ℙ' => "P",
        '㉐' => "PTE",
        'ℚ' | 'ꟴ' => "Q",
        'Ŕ' | 'Ŗ' | 'Ř' | 'Ȑ' | 'Ȓ' | 'ᴿ' | 'Ṙ' | 'Ṛ' | 'Ṝ' | 'Ṟ' | 'ℛ' | 'ℜ'
        | 'ℝ' => "R",
        '₨' => "Rs",
        'Ś' | 'Ŝ' | 'Ş' | 'Š' | 'Ș' | 'Ṡ' | 'Ṣ' | 'Ṥ' | 'Ṧ' | 'Ṩ' => "S",
        '℠' => "SM",
        'ẞ' => "SS",
        'Ţ' | 'Ť' | 'Ŧ' | 'Ț' | 'ᵀ' | 'Ṫ' | 'Ṭ' | 'Ṯ' | 'Ṱ' => "T",
        '℡' => "TEL",
        '™' => "TM",
        'Þ' => "Th",
        'Ù' | 'Ú' | 'Û' | 'Ü' | 'Ũ' | 'Ū' | 'Ŭ' | 'Ů' | 'Ű' | 'Ų' | 'Ư' | 'Ǔ'
        | 'Ǖ' | 'Ǘ' | 'Ǚ' | 'Ǜ' | 'Ȕ' | 'Ȗ' | 'ᵁ' | 'Ṳ' | 'Ṵ' | 'Ṷ' | 'Ṹ' | 'Ṻ'
        | 'Ụ' | 'Ủ' | 'Ứ' | 'Ừ' | 'Ử' | 'Ữ' | 'Ự' => "U",
        'Ṽ' | 'Ṿ' | 'ⱽ' => "V",
        'Ŵ' | 'ᵂ' | 'Ẁ' | 'Ẃ' | 'Ẅ' | 'Ẇ' | 'Ẉ' => "W",
        'Ẋ' | 'Ẍ' => "X",
        'Ý' | 'Ŷ' | 'Ÿ' | 'Ȳ' | 'Ẏ' | 'Ỳ' | 'Ỵ' | 'Ỷ' | 'Ỹ' => "Y",
        'Ź' | 'Ż' | 'Ž' | 'Ẑ' | 'Ẓ' | 'Ẕ' | 'ℤ' | 'ℨ' => "Z",
        '﹨' => "\\",
        '︳' | '︴' | '﹍' | '﹎' | '﹏' => "_",
        'ª' | 'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' | 'ǎ' | 'ǟ'
        | 'ǡ' | 'ǻ' | 'ȁ' | 'ȃ' | 'ȧ' | 'ᵃ' | 'ḁ' | 'ạ' | 'ả' | 'ấ' | 'ầ' | 'ẩ'
        | 'ẫ' | 'ậ' | 'ắ' | 'ằ' | 'ẳ' | 'ẵ' | 'ặ' | 'ₐ' => "a",
        'ẚ' => "a ",
        '℀' => "a/c",
        '℁' => "a/s",
        'æ' | 'ǣ' | 'ǽ' | '𐞃' => "ae",
        'ᵇ' | 'ḃ' | 'ḅ' | 'ḇ' => "b",
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' | 'ᶜ' | 'ḉ' => "c",
        '℅' => "c/o",
        '℆' => "c/u",
        'ð' | 'ď' | 'đ' | 'ᵈ' | 'ᶞ' | 'ḋ' | 'ḍ' | 'ḏ' | 'ḑ' | 'ḓ' | 'ⅆ' => "d",
        'ǆ' | 'ǳ' => "dz",
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' | 'ȅ' | 'ȇ' | 'ȩ'
        | 'ᵉ' | 'ḕ' | 'ḗ' | 'ḙ' | 'ḛ' | 'ḝ' | 'ẹ' | 'ẻ' | 'ẽ' | 'ế' | 'ề' | 'ể'
        | 'ễ' | 'ệ' | 'ₑ' | 'ℯ' | 'ⅇ' => "e",
        '㋎' => "eV",
        '㋍' => "erg",
        'ᶠ' | 'ḟ' => "f",
        'ﬀ' => "ff",
        'ﬃ' => "ffi",
        'ﬄ' => "ffl",
        'ﬁ' => "fi",
        'ﬂ' => "fl",
        'ĝ' | 'ğ' | 'ġ' | 'ģ' | 'ǧ' | 'ǵ' | 'ᵍ' | 'ḡ' | 'ℊ' => "g",
        'ĥ' | 'ħ' | 'ȟ' | 'ʰ' | 'ḣ' | 'ḥ' | 'ḧ' | 'ḩ' | 'ḫ' | 'ẖ' | 'ₕ' | 'ℎ'
        | 'ℏ' | '𐞕' => "h",
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' | 'ǐ' | 'ȉ' | 'ȋ'
        | 'ᵢ' | 'ḭ' | 'ḯ' | 'ỉ' | 'ị' | 'ⁱ' | 'ℹ' | 'ⅈ' => "i",
        'ĳ' => "ij",
        'ĵ' | 'ǰ' | 'ʲ' | 'ⅉ' | 'ⱼ' => "j",
        'ķ' | 'ǩ' | 'ᵏ' | 'ḱ' | 'ḳ' | 'ḵ' | 'ₖ' => "k",
        'ĺ' | 'ļ' | 'ľ' | 'ł' | 'ˡ' | 'ḷ' | 'ḹ' | 'ḻ' | 'ḽ' | 'ₗ' | 'ℓ' => "l",
        'ŀ' => "l ",
        'ǉ' => "lj",
        'ᵐ' | 'ḿ' | 'ṁ' | 'ṃ' | 'ₘ' => "m",
        'ñ' | 'ń' | 'ņ' | 'ň' | 'ŋ' | 'ǹ' | 'ᵑ' | 'ṅ' | 'ṇ' | 'ṉ' | 'ṋ' | 'ⁿ'
        | 'ₙ' => "n",
        'ǌ' => "nj",
        'º' | 'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' | 'ơ' | 'ǒ'
        | 'ǫ' | 'ǭ' | 'ǿ' | 'ȍ' | 'ȏ' | 'ȫ' | 'ȭ' | 'ȯ' | 'ȱ' | 'ᵒ' | 'ṍ' | 'ṏ'
        | 'ṑ' | 'ṓ' | 'ọ' | 'ỏ' | 'ố' | 'ồ' | 'ổ' | 'ỗ' | 'ộ' | 'ớ' | 'ờ' | 'ở'
        | 'ỡ' | 'ợ' | 'ₒ' | 'ℴ' | '𐞢' => "o",
        'œ' | 'ꟹ' => "oe",
        'ᵖ' | 'ṕ' | 'ṗ' | 'ₚ' => "p",
        '𐞥' => "q",
        'ŕ' | 'ŗ' | 'ř' | 'ȑ' | 'ȓ' | 'ʳ' | 'ᵣ' | 'ṙ' | 'ṛ' | 'ṝ' | 'ṟ' => "r",
        'ś' | 'ŝ' | 'ş' | 'š' | 'ſ' | 'ș' | 'ˢ' | 'ṡ' | 'ṣ' | 'ṥ' | 'ṧ' | 'ṩ'
        | 'ẛ' | 'ₛ' => "s",
        'ß' => "ss",
        'ﬅ' | 'ﬆ' => "st",
        'ţ' | 'ť' | 'ŧ' | 'ț' | 'ᵗ' | 'ṫ' | 'ṭ' | 'ṯ' | 'ṱ' | 'ẗ' | 'ₜ' => "t",
        'þ' => "th",
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' | 'ư' | 'ǔ'
        | 'ǖ' | 'ǘ' | 'ǚ' | 'ǜ' | 'ȕ' | 'ȗ' | 'ᵘ' | 'ᵤ' | 'ṳ' | 'ṵ' | 'ṷ' | 'ṹ'
        | 'ṻ' | 'ụ' | 'ủ' | 'ứ' | 'ừ' | 'ử' | 'ữ' | 'ự' => "u",
        'ᵛ' | 'ᵥ' | 'ṽ' | 'ṿ' => "v",
        'ŵ' | 'ʷ' | 'ẁ' | 'ẃ' | 'ẅ' | 'ẇ' | 'ẉ' | 'ẘ' => "w",
        'ˣ' | 'ẋ' | 'ẍ' | 'ₓ' => "x",
        'ý' | 'ÿ' | 'ŷ' | 'ȳ' | 'ʸ' | 'ẏ' | 'ẙ' | 'ỳ' | 'ỵ' | 'ỷ' | 'ỹ' => "y",
        'ź' | 'ż' | 'ž' | 'ᶻ' | 'ẑ' | 'ẓ' | 'ẕ' => "z",
        '㆒' => "一",
        '㆜' => "丁",
        '㆔' => "三",
        '㆖' => "上",
        '㆘' => "下",
        '㆛' => "丙",
        '㆗' => "中",
        '㆚' => "乙",
        '㆓' => "二",
        '㆟' => "人",
        '㋿' => "令和",
        '〸' => "十",
        '〹' => "卄",
        '〺' => "卅",
        '🉑' => "可",
        '㆕' => "四",
        '㆞' => "地",
        '㆝' => "天",
        '🉐' => "得",
        '⺟' => "母",
        '㆙' => "甲",
        '⻳' => "龟",
        _ => return None,
    })
}

fn shortened_identifier(word: &str) -> String {
    debug_assert!(word.is_ascii());
    // FNV-1a over the entire lowercased identifier, including the discarded tail.
    let hash = word.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(b.to_ascii_lowercase())).wrapping_mul(0x0100_0000_01b3)
    });
    let prefix = &word[..MAX_TOKEN_CHARS - HASH_SUFFIX_CHARS];
    format!("{prefix}h{hash:016x}")
}

fn separator(c: char) -> bool {
    matches!(c, '_' | '-' | '.' | ':' | '/' | '\\')
}

fn identifier(word: &str, mut emit: impl FnMut(&str)) {
    let word = word.trim_matches(separator);
    if word.is_empty() {
        return;
    }
    emit(word);
    for part in word.split(separator).filter(|p| !p.is_empty()) {
        if part != word {
            emit(part);
        }
        // Only ASCII runs reach this point. Split HTTP|Server as well as get|HTTP.
        let bytes = part.as_bytes();
        let mut start = 0;
        for i in 1..bytes.len() {
            if bytes[i].is_ascii_uppercase()
                && (!bytes[i - 1].is_ascii_uppercase()
                    || bytes.get(i + 1).is_some_and(u8::is_ascii_lowercase))
            {
                emit(&part[start..i]);
                start = i;
            }
        }
        if start != 0 {
            emit(&part[start..]);
        }
    }
}

// Emit slices in document order, preserving case for identifier splitting.
// Consumers lowercase the emitted text. Return whether any identifier was cut.
fn visit_tokens(text: &str, mut emit: impl FnMut(&str)) -> bool {
    let text = normalize(text);
    let mut shortened = false;
    let mut chars = text.char_indices().peekable();
    while let Some((start, c)) = chars.next() {
        if is_cjk(c) {
            let mut prev = start;
            while let Some((pos, next)) = chars.next_if(|&(_, ch)| is_cjk(ch)) {
                emit(&text[prev..pos + next.len_utf8()]);
                prev = pos;
            }
            if prev == start {
                emit(&text[start..start + c.len_utf8()]);
            }
        } else if c.is_ascii_alphanumeric() {
            while chars
                .next_if(|&(_, ch)| ch.is_ascii_alphanumeric() || separator(ch))
                .is_some()
            {}
            let end = chars.peek().map_or(text.len(), |&(pos, _)| pos);
            identifier(&text[start..end], |word| {
                // Only ASCII reaches identifier(), so byte and scalar counts agree.
                if word.len() > MAX_TOKEN_CHARS {
                    shortened = true;
                    emit(&shortened_identifier(word));
                } else {
                    emit(word);
                }
            });
        }
    }
    shortened
}

fn scan(text: &str, shortened: &mut bool) -> Vec<String> {
    let mut tokens = Vec::new();
    *shortened |= visit_tokens(text, |token| tokens.push(token.to_ascii_lowercase()));
    tokens
}

/// Document tokens include whole identifiers, subwords and overlapping Han bigrams.
pub fn tokenize(text: &str) -> Vec<String> {
    let mut shortened = false;
    scan(text, &mut shortened)
}

/// Join tokens the way the entry and digest FTS tables store them.
pub fn joined(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    visit_tokens(text, |token| {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(token);
    });
    out.make_ascii_lowercase();
    out
}

/// Unique query terms in first-occurrence order and a flag for any input,
/// term-count or individual identifier truncation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueryTokens {
    pub tokens: Vec<String>,
    #[serde(alias = "query_truncated")]
    pub query_truncated: bool,
}

pub(crate) fn query_prefix(query: &str) -> &str {
    query
        .char_indices()
        .nth(MAX_QUERY_CHARS)
        .map_or(query, |(end, _)| &query[..end])
}

/// Bound input before tokenization. Only *distinct* terms consume FTS slots.
pub fn query_tokens_with_status(query: &str) -> QueryTokens {
    let prefix = query_prefix(query);
    let mut query_truncated = prefix.len() < query.len();
    let mut seen = HashSet::new();
    let mut tokens = Vec::new();
    for token in scan(prefix, &mut query_truncated) {
        if seen.insert(token.clone()) {
            if tokens.len() == MAX_QUERY_TERMS {
                query_truncated = true;
                break;
            }
            tokens.push(token);
        }
    }
    QueryTokens {
        tokens,
        query_truncated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_chinese_runs_to_overlapping_bigrams() {
        assert_eq!(tokenize("广告点击"), vec!["广告", "告点", "点击"]);
        assert_eq!(tokenize("广告"), vec!["广告"]);
        assert_eq!(tokenize("广"), vec!["广"]);
    }

    #[test]
    fn keeps_latin_runs_whole_and_lower_case() {
        assert_eq!(tokenize("广告SDK"), vec!["广告", "sdk"]);
        assert_eq!(tokenize("UPPER"), vec!["upper"]);
        assert_eq!(tokenize("广告Click"), vec!["广告", "click"]);
    }

    #[test]
    fn splits_on_underscore_like_fts5_unicode61() {
        assert_eq!(
            tokenize("codegraph_index"),
            vec!["codegraph_index", "codegraph", "index"]
        );
        assert_eq!(
            tokenize("adx_admin_backend"),
            vec!["adx_admin_backend", "adx", "admin", "backend"]
        );
    }

    #[test]
    fn keeps_document_order_across_mixed_runs() {
        assert_eq!(
            tokenize("我今天在改广告SDK"),
            vec!["我今", "今天", "天在", "在改", "改广", "广告", "sdk"]
        );
        assert_eq!(tokenize("a广b"), vec!["a", "广", "b"]);
    }

    #[test]
    fn drops_separators_and_empty_input() {
        assert_eq!(tokenize(""), Vec::<String>::new());
        assert_eq!(tokenize("  ,。!? \t\n"), Vec::<String>::new());
        assert_eq!(tokenize("--广告--"), vec!["广告"]);
    }

    #[test]
    fn normalizes_width_compatibility_and_latin_marks() {
        assert_eq!(
            tokenize("ＡＢＣ１２３，　① K Ⅳ oﬃce ²"),
            ["abc123", "1", "k", "iv", "office", "2"]
        );
        assert_eq!(
            tokenize("Café cafe\u{301} München niño Straße Łódź Žlutý Æsir"),
            [
                "cafe", "cafe", "munchen", "nino", "strasse", "lodz", "zluty", "aesir"
            ]
        );
    }

    #[test]
    fn normalizes_compatibility_ideographs_and_styled_identifiers() {
        assert_eq!(
            tokenize("ＡＢ＿ｃＤ：：Ｅ－ｆ．ｇ"),
            tokenize("AB_cD::E-f.g")
        );
        assert_eq!(
            tokenize("𝑨𝒍𝒑𝒉𝒂 𝐱𝟙 ǘ Ḍ Ǎ Å"),
            ["alpha", "x1", "u", "d", "a", "a"]
        );
        assert_eq!(tokenize("神車 ㍻ ㊤"), tokenize("神車 平成 上"));
        assert_eq!(tokenize("\u{20000}中\u{2fa1f}"), ["𠀀中", "中\u{2fa1f}"]);
    }

    #[test]
    fn han_supplementary_runs_stop_at_emoji() {
        assert_eq!(tokenize("甲𠀀乙🚀𠀀 𠀀𠀁"), ["甲𠀀", "𠀀乙", "𠀀", "𠀀𠀁"]);
    }

    #[test]
    fn identifier_components_preserve_whole_and_acronyms() {
        assert_eq!(
            tokenize("getHTTPResponse camelCase HTTPServer"),
            [
                "gethttpresponse",
                "get",
                "http",
                "response",
                "camelcase",
                "camel",
                "case",
                "httpserver",
                "http",
                "server"
            ]
        );
        assert_eq!(
            tokenize("snake_case::kebab-case.rs"),
            [
                "snake_case::kebab-case.rs",
                "snake",
                "case",
                "kebab",
                "case",
                "rs"
            ]
        );
    }

    #[test]
    fn long_tokens_keep_a_stable_tail_fingerprint() {
        let prefix = "a".repeat(MAX_TOKEN_CHARS);
        assert_eq!(joined(&prefix), prefix);
        assert!(!query_tokens_with_status(&prefix).query_truncated);
        let a = format!("{prefix}b");
        let b = format!("{prefix}c");
        let token = joined(&a);
        assert_eq!(token.len(), MAX_TOKEN_CHARS);
        assert_eq!(token, joined(&a.to_uppercase()));
        assert_ne!(token, joined(&b));
        assert!(query_tokens_with_status(&a).query_truncated);
        assert_eq!(query_tokens_with_status(&a).tokens, [token]);
    }

    #[test]
    fn joined_preserves_order_repeats_compatibility_and_long_token_hashes() {
        let long = "A".repeat(129);
        let text = format!("甲𠀀乙🧭神車 ＡＢＣ HTTPServer/x.rs 甲甲甲 {long}");
        let expected = format!(
            "甲𠀀 𠀀乙 神車 abc httpserver/x.rs httpserver http server x rs 甲甲 甲甲 {}hba20d66a82fdb40c",
            "a".repeat(111)
        );
        assert_eq!(joined(&text), expected);
        assert_eq!(tokenize(&text).join(" "), expected);
        assert!(query_tokens_with_status(&text).query_truncated);
    }

    #[test]
    fn joined_keeps_scalar_boundaries_and_only_spaces_between_tokens() {
        for (text, expected) in [
            ("", ""),
            (" ，!?:./--__🚀\n", ""),
            ("𠀀", "𠀀"),
            (" 𠀀𠀁中SDK甲𠀀 🚀𠀁 ", "𠀀𠀁 𠀁中 sdk 甲𠀀 𠀁"),
            (
                "Ｃａｆé Cafe\u{301} Straße oﬃce ①",
                "cafe cafe strasse office 1",
            ),
            ("!a中a中a!", "a 中 a 中 a"),
        ] {
            assert_eq!(joined(text), expected, "{text}");
            assert_eq!(tokenize(text).join(" "), expected);
        }
        let full_width = "Ａ".repeat(MAX_TOKEN_CHARS);
        assert_eq!(joined(&full_width), "a".repeat(MAX_TOKEN_CHARS));
        assert!(!query_tokens_with_status(&full_width).query_truncated);
        let longer = format!("{full_width}Ａ");
        assert_eq!(joined(&longer), joined(&"a".repeat(MAX_TOKEN_CHARS + 1)));
        assert!(query_tokens_with_status(&longer).query_truncated);
    }

    #[test]
    fn query_caps_report_only_actual_loss() {
        let exact = (0..MAX_QUERY_TERMS)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(!query_tokens_with_status(&format!("{exact} 0")).query_truncated);
        let over = query_tokens_with_status(&format!("{exact} extra"));
        assert!(over.query_truncated);
        assert_eq!(over.tokens.len(), MAX_QUERY_TERMS);
        assert!(!query_tokens_with_status(&"🚀".repeat(MAX_QUERY_CHARS)).query_truncated);
        assert!(query_tokens_with_status(&"🚀".repeat(MAX_QUERY_CHARS + 1)).query_truncated);
    }
}
