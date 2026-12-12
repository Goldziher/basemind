const LIMIT: usize = 3;
static GLOBAL: i32 = 0;
fn helper(value: i32) -> i32 {
    let doubled = value * 2;
//                ^ defined: 3
    doubled + GLOBAL
//  ^ defined: 4
//            ^ defined: 2
}
fn run(count: usize) -> usize {
    let mut total = 0;
    for step in 0..count {
//                 ^ defined: 10
        total += step + LIMIT;
//      ^ defined: 11
//               ^ defined: 12
//                      ^ defined: 1
    }
    let result = helper(1);
//               ^ defined: 3
    total + result as usize
//  ^ defined: 11
//          ^ defined: 19
}
fn closures(base: i32) -> i32 {
    let add = |extra: i32, more| base + extra + more;
//                               ^ defined: 25
//                                      ^ defined: 26
//                                              ^ defined: 26
    add(1, 2)
//  ^ defined: 26
}
fn nested() -> i32 {
    fn inner(n: i32) -> i32 { n }
//                            ^ defined: 34
    inner(1)
//  ^ defined: 34
}
