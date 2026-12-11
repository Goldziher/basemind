const LIMIT: usize = 10;
static GREETING: &str = "hi";
type Count = usize;

struct Point {
    x: i32,
    y: i32,
}

enum Shape {
    Dot,
    Line(Point),
}

trait Named {
    fn name(&self) -> String;
}

union Bits {
    i: i32,
    f: f32,
}

extern "C" {
    fn c_abs(x: i32) -> i32;
}

fn helper() -> Count {
//             ^ defined: 3
    LIMIT
//  ^ defined: 1
}

fn caller(p: Point) -> usize {
//           ^ defined: 5
    later() + helper() + GREETING.len()
//  ^ defined: 42
//            ^ defined: 28
//                       ^ defined: 2
}

fn later() -> usize {
    0
}

fn uses_types(s: Shape, n: &dyn Named, b: Bits) -> i32 {
//               ^ defined: 10
//                              ^ defined: 15
//                                        ^ defined: 19
    c_abs(1)
//  ^ defined: 25
}

fn outer() -> i32 {
    fn inner() -> i32 {
        LIMIT as i32
//      ^ defined: 1
    }
    let total = inner() + INNER_CONST;
//              ^ defined: 55
//                        ^ defined: 62
    const INNER_CONST: i32 = 1;
    total
//  ^ defined: 59
}

fn limit_shadow() -> i32 {
    const LIMIT: i32 = 5;
    LIMIT
//  ^ defined: 68
}
