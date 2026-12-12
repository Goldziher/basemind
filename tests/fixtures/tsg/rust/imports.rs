use std::collections::HashMap;
use std::fmt::{self, Display};
use std::io::Write as IoWrite;
use std::sync::*;
use std::{cmp::min, mem::swap as exchange};
extern crate serde as serde_lib;

fn build() -> HashMap<String, u32> {
//            ^ defined: 1
    HashMap::new()
//  ^ defined: 1
}

struct Item;

impl Display for Item {
//   ^ defined: 2
//               ^ defined: 14
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
//                        ^ defined: 2
//                                           ^ defined: 2
        Ok(())
    }
}

fn flush(w: &mut dyn IoWrite) {
//                   ^ defined: 3
}

fn uses_glob() {
    let _m = Mutex::new(0);
//           ^ defined:
}

fn local_use() -> u32 {
    use std::cmp::max;
    max(1, 2)
//  ^ defined: 36
}

fn grouped(a: &mut u32, b: &mut u32) -> u32 {
    exchange(a, b);
//  ^ defined: 5
    min(*a, *b)
//  ^ defined: 5
}

fn use_serde() {
    serde_lib::to_string();
//  ^ defined: 6
}
