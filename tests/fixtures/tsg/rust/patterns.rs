const ZERO: u32 = 0;

fn classify(v: Vec<u32>, flag: bool) -> u32 {
    match v.as_slice() {
//        ^ defined: 3
        [first, .., last] => first + last,
//                           ^ defined: 6
//                                   ^ defined: 6
        [only] if flag => only,
//                ^ defined: 3
//                        ^ defined: 9
        _ => 0,
    }
}

fn bounded(n: u32) -> u32 {
    match n {
//        ^ defined: 16
        small @ 0..=9 => small,
//                       ^ defined: 19
        1 | 2 => n,
//               ^ defined: 16
        other => other,
//               ^ defined: 23
    }
}

fn is_zero(n: u32) -> bool {
    match n {
        ZERO => true,
//      ^ defined: 1
        _ => false,
    }
}

fn iflet(opt: Option<u32>) -> u32 {
    if let Some(v) = opt {
//                   ^ defined: 36
        v + 1
//      ^ defined: 37
    } else {
        opt.unwrap_or(v)
//      ^ defined: 36
//                    ^ defined:
    }
}

fn drain(mut stack: Vec<u32>) -> u32 {
    let mut sum = 0;
    while let Some(top) = stack.pop() {
//                        ^ defined: 48
        sum += top;
//      ^ defined: 49
//             ^ defined: 50
    }
    sum
//  ^ defined: 49
}

struct Cfg {
    name: String,
    level: u32,
}

fn read(cfg: &Cfg) -> u32 {
    let Cfg { name: label, level } = cfg;
//      ^ defined: 60
//            ^ defined: 61
//                         ^ defined: 62
//                                   ^ defined: 65
    let _ = label;
//          ^ defined: 66
    level
//  ^ defined: 66
}

fn arms(v: Option<u32>) -> u32 {
    match v {
//        ^ defined: 77
        Some(n) => n,
//                 ^ defined: 80
        None => n,
//              ^ defined:
    }
}
