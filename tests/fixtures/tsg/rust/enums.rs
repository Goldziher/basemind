enum Kind {
    Red,
    Green(u32),
    Blue { shade: u8 },
}

fn pick(k: Kind) -> u32 {
    match k {
//        ^ defined: 7
        Kind::Red => 1,
//            ^ defined: 2
//      ^ defined: 1
        Kind::Green(n) => n,
//            ^ defined: 3
//                        ^ defined: 13
        Kind::Blue { shade } => shade as u32,
//            ^ defined: 4
//                              ^ defined: 16
    }
}

impl Kind {
    fn is_red(&self) -> bool {
        match self {
//            ^ defined: 23
            Self::Red => true,
//                ^ defined: 2
//          ^ defined: 1
            _ => false,
        }
    }
}

struct Pair {
    left: u32,
    right: u32,
}

fn sum(p: Pair) -> u32 {
    let Pair { left, right } = p;
//      ^ defined: 34
//             ^ defined: 35
//                   ^ defined: 36
//                             ^ defined: 39
    left + right
//  ^ defined: 40
//         ^ defined: 40
}

fn build() -> Kind {
    Kind::Green(3)
//        ^ defined: 3
//  ^ defined: 1
}
