const TOP: u32 = 0;

mod outer {
    pub const DEPTH: u32 = 1;

    pub fn make() -> Wrapper {
//                   ^ defined: 14
        Wrapper { value: DEPTH }
//      ^ defined: 14
//                ^ defined: 15
//                       ^ defined: 4
    }

    pub struct Wrapper {
        pub value: u32,
    }

    pub mod inner {
        pub fn deep() -> u32 {
            0
        }

        pub fn reach() -> u32 {
            deep()
//          ^ defined: 19
        }
    }
}

mod isolated {
    pub fn peek() -> u32 {
        TOP
//      ^ defined:
    }
}

mod imported {
    use super::TOP;

    pub fn peek() -> u32 {
        TOP
//      ^ defined: 38
    }
}

fn reach_in() -> u32 {
    outer::make();
//         ^ defined: 6
//  ^ defined: 3
    outer::inner::deep()
//                ^ defined: 19
//         ^ defined: 18
//  ^ defined: 3
}
