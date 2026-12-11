struct Point { x: i32, y: i32 }
enum Shape { Dot(i32), Line { len: i32 }, Empty }
fn describe(point: Point, pair: (i32, i32)) -> i32 {
    let Point { x, y: height } = point;
//                               ^ defined: 3
    let (left, right) = pair;
//                      ^ defined: 3
    left + right + x + height
//  ^ defined: 6
//         ^ defined: 6
//                 ^ defined: 4
//                     ^ defined: 4
}
fn measure(shape: Shape, maybe: Option<i32>) -> i32 {
    if let Some(found) = maybe {
//                       ^ defined: 14
        return found;
//             ^ defined: 15
    }
    while let Some(next) = maybe {
        return next;
//             ^ defined: 20
    }
    match shape {
        Shape::Dot(radius) => radius,
//                            ^ defined: 25
        Shape::Line { len } => len,
//                             ^ defined: 27
        Shape::Empty => 0,
        other => measure(other, None),
//               ^ defined: 14
//                       ^ defined: 30
    }
}
fn later() -> i32 {
    let first = second;
//              ^ defined: 38
    let second = 2;
    first + second
//  ^ defined: 36
//          ^ defined: 38
}
