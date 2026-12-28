//! The syllables of Pinyin.

use heapless::Vec;

/// What is typed before something is chosen has fewer letters.
pub(super) const MAX_LETTERS: usize = 40;

/// Sorted table of standard Mandarin Pinyin syllables (including `nv`/`lv`/`nve`/`lve`).
pub(super) const VALID_SYLLABLES: &[&str] = &[
    "a", "ai", "an", "ang", "ao", "ba", "bai", "ban", "bang", "bao", "bei", "ben", "beng", "bi",
    "bian", "biao", "bie", "bin", "bing", "bo", "bu", "ca", "cai", "can", "cang", "cao", "ce",
    "cei", "cen", "ceng", "cha", "chai", "chan", "chang", "chao", "che", "chen", "cheng", "chi",
    "chong", "chou", "chu", "chua", "chuai", "chuan", "chuang", "chui", "chun", "chuo", "ci",
    "cong", "cou", "cu", "cuan", "cui", "cun", "cuo", "da", "dai", "dan", "dang", "dao", "de",
    "dei", "den", "deng", "di", "dia", "dian", "diao", "die", "ding", "diu", "dong", "dou", "du",
    "duan", "dui", "dun", "duo", "e", "ei", "en", "eng", "er", "fa", "fan", "fang", "fei", "fen",
    "feng", "fiao", "fo", "fou", "fu", "ga", "gai", "gan", "gang", "gao", "ge", "gei", "gen",
    "geng", "gong", "gou", "gu", "gua", "guai", "guan", "guang", "gui", "gun", "guo", "ha", "hai",
    "han", "hang", "hao", "he", "hei", "hen", "heng", "hm", "hng", "hong", "hou", "hu", "hua",
    "huai", "huan", "huang", "hui", "hun", "huo", "ji", "jia", "jian", "jiang", "jiao", "jie",
    "jin", "jing", "jiong", "jiu", "ju", "juan", "jue", "jun", "ka", "kai", "kan", "kang", "kao",
    "ke", "kei", "ken", "keng", "kong", "kou", "ku", "kua", "kuai", "kuan", "kuang", "kui", "kun",
    "kuo", "la", "lai", "lan", "lang", "lao", "le", "lei", "leng", "li", "lia", "lian", "liang",
    "liao", "lie", "lin", "ling", "liu", "lo", "long", "lou", "lu", "luan", "lue", "lun", "luo",
    "lv", "lve", "m", "ma", "mai", "man", "mang", "mao", "me", "mei", "men", "meng", "mi", "mian",
    "miao", "mie", "min", "ming", "miu", "mo", "mou", "mu", "n", "na", "nai", "nan", "nang", "nao",
    "ne", "nei", "nen", "neng", "ng", "ni", "nian", "niang", "niao", "nie", "nin", "ning", "niu",
    "nong", "nou", "nu", "nuan", "nue", "nun", "nuo", "nv", "nve", "o", "ou", "pa", "pai", "pan",
    "pang", "pao", "pei", "pen", "peng", "pi", "pian", "piao", "pie", "pin", "ping", "po", "pou",
    "pu", "qi", "qia", "qian", "qiang", "qiao", "qie", "qin", "qing", "qiong", "qiu", "qu", "quan",
    "que", "qun", "ran", "rang", "rao", "re", "ren", "reng", "ri", "rong", "rou", "ru", "rua",
    "ruan", "rui", "run", "ruo", "sa", "sai", "san", "sang", "sao", "se", "sen", "seng", "sha",
    "shai", "shan", "shang", "shao", "she", "shei", "shen", "sheng", "shi", "shou", "shu", "shua",
    "shuai", "shuan", "shuang", "shui", "shun", "shuo", "si", "song", "sou", "su", "suan", "sui",
    "sun", "suo", "ta", "tai", "tan", "tang", "tao", "te", "tei", "teng", "ti", "tian", "tiao",
    "tie", "ting", "tong", "tou", "tu", "tuan", "tui", "tun", "tuo", "wa", "wai", "wan", "wang",
    "wei", "wen", "weng", "wo", "wu", "xi", "xia", "xian", "xiang", "xiao", "xie", "xin", "xing",
    "xiong", "xiu", "xu", "xuan", "xue", "xun", "ya", "yan", "yang", "yao", "ye", "yi", "yin",
    "ying", "yo", "yong", "you", "yu", "yuan", "yue", "yun", "za", "zai", "zan", "zang", "zao",
    "ze", "zei", "zen", "zeng", "zha", "zhai", "zhan", "zhang", "zhao", "zhe", "zhei", "zhen",
    "zheng", "zhi", "zhong", "zhou", "zhu", "zhua", "zhuai", "zhuan", "zhuang", "zhui", "zhun",
    "zhuo", "zi", "zong", "zou", "zu", "zuan", "zui", "zun", "zuo",
];

pub(super) fn is_valid_syllable(s: &str) -> bool {
    VALID_SYLLABLES.binary_search(&s).is_ok()
}

/// Splits raw pinyin input (e.g. `"zhongwen"` or `"xi'an"`) into syllable byte ranges
/// using DP minimizing syllable count (tie-breaking on longer first syllable).
#[must_use]
pub fn segment_pinyin(input: &str) -> Vec<(usize, usize), MAX_LETTERS> {
    let mut out = Vec::new();
    let input = &input[..input.floor_char_boundary(MAX_LETTERS)];
    let bytes = input.as_bytes();
    let mut seg_start = 0usize;

    while seg_start < bytes.len() {
        if bytes[seg_start] == b'\'' {
            seg_start += 1;
            continue;
        }
        let mut seg_end = seg_start;
        while seg_end < bytes.len() && bytes[seg_end] != b'\'' {
            seg_end += 1;
        }
        let chunk = &input[seg_start..seg_end];
        let n = chunk.len();
        if n == 0 {
            continue;
        }

        // DP over chunk[0..n]: cost = (num_invalid_chars, num_syllables)
        let mut dp = [(u16::MAX, u16::MAX); MAX_LETTERS + 1];
        let mut prev = [0usize; MAX_LETTERS + 1];
        dp[0] = (0, 0);

        for i in 0..n {
            if dp[i].0 == u16::MAX {
                continue;
            }
            let max_len = (n - i).min(6);
            let mut matched_any = false;
            for len in (1..=max_len).rev() {
                if is_valid_syllable(&chunk[i..i + len]) {
                    let cand = (dp[i].0, dp[i].1.saturating_add(1));
                    if cand < dp[i + len] {
                        dp[i + len] = cand;
                        prev[i + len] = i;
                    }
                    matched_any = true;
                }
            }
            if !matched_any {
                // Allow partial / initial consonant (e.g. "zh", "z", "sh") as a 1-char token
                let cand = (dp[i].0.saturating_add(1), dp[i].1.saturating_add(1));
                if cand < dp[i + 1] {
                    dp[i + 1] = cand;
                    prev[i + 1] = i;
                }
            }
        }

        let first = out.len();
        let mut cur = n;
        while cur > 0 {
            let p = prev[cur];
            // There is one for each letter at most.
            let _ = out.push((seg_start + p, seg_start + cur));
            cur = p;
        }
        out[first..].reverse();
        seg_start = seg_end;
    }

    out
}
