use std::collections::{HashMap, HashSet as Set};
use std::io::{self, Read};
mod shapes {
    pub fn area(side: i32) -> i32 { side * side }
//                                  ^ defined: 4
    pub fn double(side: i32) -> i32 { area(side) * 2 }
//                                    ^ defined: 4
}
struct Wrapper<T> { inner: T }
//                         ^ defined: 9
impl<T> Wrapper<T> {
    fn new(inner: T) -> Wrapper<T> { Wrapper { inner } }
//                ^ defined: 11
//                                   ^ defined: 9
//                                             ^ defined: 12
    fn get(&self) -> &T { &self.inner }
//                    ^ defined: 11
//                         ^ defined: 16
}
fn build() -> HashMap<String, Set<i32>> {
//            ^ defined: 1
//                            ^ defined: 1
    let reader: Option<&dyn Read> = None;
//                          ^ defined: 2
    let stream = io::stdin();
//               ^ defined: 2
    HashMap::new()
//  ^ defined: 1
}
trait Named { fn name(&self) -> String; }
fn label(item: &impl Named) -> String { item.name() }
macro_rules! shout { () => {}; }
fn call() { shout!(); }
//          ^ defined: 32
