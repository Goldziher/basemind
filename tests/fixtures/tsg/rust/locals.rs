fn shadow(x: i32) -> i32 {
    let x = x + 1;
//          ^ defined: 1
    let x = x * 2;
//          ^ defined: 2
    x
//  ^ defined: 4
}

fn parse(input: Option<u32>) -> u32 {
    let Some(value) = input else {
//                    ^ defined: 10
        return 0;
    };
    let Some(other) = input else {
        return other;
//             ^ defined:
    };
    value + other
//  ^ defined: 11
//          ^ defined: 15
}

fn closures(base: u32) -> u32 {
    let add = |n: u32| n + base;
//                     ^ defined: 25
//                         ^ defined: 24
    let twice = |n| add(n) * 2;
//                  ^ defined: 25
//                      ^ defined: 28
    twice(base)
//  ^ defined: 28
//        ^ defined: 24
}

fn pairs(items: Vec<(u32, u32)>) -> u32 {
    let mut total = 0;
    for (a, b) in items {
//                ^ defined: 36
        total += a * b;
//      ^ defined: 37
//               ^ defined: 38
//                   ^ defined: 38
    }
    total
//  ^ defined: 37
}

fn each(x: Vec<u32>) -> u32 {
    let mut acc = 0;
    for x in x {
//           ^ defined: 49
        acc += x;
//      ^ defined: 50
//             ^ defined: 51
    }
    acc
}

fn blocks() -> u32 {
    let v = 1;
    {
        let v = v + 1;
//              ^ defined: 61
        v
//      ^ defined: 63
    }
    v
//  ^ defined: 61
}
