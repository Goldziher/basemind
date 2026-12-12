struct Counter {
    count: u32,
    step: Step,
}

struct Step {
    by: u32,
}

trait Greet {
    fn hello(&self) -> u32;
    fn twice_hello(&self) -> u32 {
        self.hello() + self.hello()
//           ^ defined: 11
//                          ^ defined: 11
    }
}

impl Counter {
//   ^ defined: 1
    fn new() -> Self {
//              ^ defined: 1
        Counter { count: 0, step: Step { by: 1 } }
//      ^ defined: 1
//                ^ defined: 2
//                          ^ defined: 3
//                                ^ defined: 6
//                                       ^ defined: 7
    }

    fn blank() -> Self {
        Self { count: 0, step: Step { by: 0 } }
//      ^ defined: 1
//             ^ defined: 2
    }

    fn bump(&mut self) -> u32 {
        self.count += self.step.by;
//      ^ defined: 37
//           ^ defined: 2
//                    ^ defined: 37
//                         ^ defined: 3
//                              ^ defined: 7
        self.count
//           ^ defined: 2
    }

    fn twice(&self) -> u32 {
        self.peek() + Self::LIMIT
//           ^ defined: 57
//                    ^ defined: 1
//                          ^ defined: 55
    }

    const LIMIT: u32 = 9;

    fn peek(&self) -> u32 {
        self.count
//           ^ defined: 2
    }
}

impl Greet for Counter {
//   ^ defined: 10
//             ^ defined: 1
    fn hello(&self) -> u32 {
        self.count
//           ^ defined: 2
    }
}

fn run(c: Counter, s: &Step) -> u32 {
//        ^ defined: 1
//                     ^ defined: 6
    let made = Counter::new();
//             ^ defined: 1
//                      ^ defined: 21
    c.hello() + s.by + made.twice()
//  ^ defined: 72
//    ^ defined: 66
//              ^ defined: 72
//                ^ defined: 7
//                     ^ defined: 75
//                          ^ defined:
}

struct Wrapper<T> {
    inner: T,
//         ^ defined: 87
}

impl<T> Wrapper<T> {
//      ^ defined: 87
//              ^ defined: 92
    fn get(&self) -> &T {
//                    ^ defined: 92
        &self.inner
//            ^ defined: 88
    }
}
