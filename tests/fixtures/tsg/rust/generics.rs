trait Shape {
    fn area(&self) -> f64;
}

struct Boxed<T: Shape> {
//              ^ defined: 1
    item: T,
//        ^ defined: 5
}

fn total<T, U>(a: T, b: U) -> T
//                ^ defined: 11
//                            ^ defined: 11
//                      ^ defined: 11
where
    T: Shape,
//     ^ defined: 1
//  ^ defined: 11
    U: Shape + Clone,
//     ^ defined: 1
//  ^ defined: 11
{
    a
//  ^ defined: 11
}

struct Holder<'a> {
    text: &'a str,
//         ^ defined: 27
}

fn longest<'x>(a: &'x str, b: &'x str) -> &'x str {
//                 ^ defined: 32
//                             ^ defined: 32
//                                         ^ defined: 32
    a
//  ^ defined: 32
}

struct Buffer<const N: usize> {
    data: [u8; N],
//             ^ defined: 40
}

fn first<T>(items: Vec<T>) -> Option<T> {
//                     ^ defined: 45
//                                   ^ defined: 45
    None
}
