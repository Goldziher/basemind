package main

var global = 1

func scopes(n int) int {
    total := 0
    for i := 0; i < n; i++ {
//              ^ defined: 7
//                  ^ defined: 5
//                     ^ defined: 7
        total += i
//      ^ defined: 6
//               ^ defined: 7
    }
    if v := total; v > 0 {
//          ^ defined: 6
//                 ^ defined: 15
        return v
//             ^ defined: 15
    } else if w := v + 1; w > 1 {
//                 ^ defined: 15
//                        ^ defined: 20
        return w
//             ^ defined: 20
    }
    fn := func(k int) int {
        return k + total + global
//             ^ defined: 26
//                 ^ defined: 6
//                         ^ defined: 3
    }
    switch y := fn(1); y {
//              ^ defined: 26
//                     ^ defined: 32
    case 1:
        z := y
//           ^ defined: 32
        return z
//             ^ defined: 36
    }
    return 0
}

func shadow() int {
    x := 1
    {
        x := 2
        _ = x
//          ^ defined: 45, 47
    }
    return x
//         ^ defined: 45
}

func kind(x interface{}) string {
    switch t := x.(type) {
//              ^ defined: 55
    case int:
        return describe(t)
//             ^ defined:
//                      ^ defined: 56
    }
    return ""
}

func send(ch chan int) {
    select {
    case v := <-ch:
//              ^ defined: 66
        _ = v
//          ^ defined: 68
    }
}
