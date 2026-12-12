macro_rules! square {
    ($x:expr) => {
        $x * $x
    };
}

fn use_macro() -> u32 {
    let side = 3;
    square!(side)
//  ^ defined: 1
//          ^ defined:
}

fn use_side(side: u32) -> u32 {
    side
//  ^ defined: 14
}
