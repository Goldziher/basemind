const TAG: &str = "t";

struct Gauge {
    level: u32,
}

impl Gauge {
    fn read(&self) -> u32 {
        let level = 3;
        self.level + level
//           ^ defined: 4
//                   ^ defined: 9
    }

    fn make() -> u32 {
        1
    }

    fn use_make() -> u32 {
        make()
//      ^ defined:
    }
}

fn helper() -> u32 {
    0
}

fn call(g: Gauge) -> u32 {
    g.helper()
//  ^ defined: 29
//    ^ defined:
}

fn outer(arg: u32) -> u32 {
    let hidden = arg;
//               ^ defined: 35
    fn inner() -> u32 {
        hidden
//      ^ defined:
    }
    fn inner_param() -> u32 {
        arg
//      ^ defined:
    }
    inner() + inner_param() + hidden
//                            ^ defined: 36
}
