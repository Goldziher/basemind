package p

var v = []int{1}

func initializer() int {
    if v := len(v); v > 0 {
//              ^ defined: 3
//                  ^ defined: 6
        return v
//             ^ defined: 6
    }
    return 0
}

func ranged() int {
    for _, v := range v {
//                    ^ defined: 3
        return v
//             ^ defined: 16
    }
    return 0
}

func counted() int {
    for v := len(v); v < 3; v++ {
//               ^ defined: 3
//                   ^ defined: 25
//                          ^ defined: 25
        return v
//             ^ defined: 25
    }
    return 0
}

func switched() int {
    switch v := v[0]; v {
//              ^ defined: 3
//                    ^ defined: 36
    case 1:
        return v
//             ^ defined: 36
    }
    return 0
}

func typed(v interface{}) int {
    switch v := v.(type) {
//              ^ defined: 46
    case int:
        return v
//             ^ defined: 47
    }
    return 0
}

func received(v chan int) int {
    select {
    case v := <-v:
//              ^ defined: 56
        return v
//             ^ defined: 58
    }
    return 0
}
