package main

import "fmt"

const Limit = 10

var counter int

func helper(a int, b string) int {
    x := a + Limit
//       ^ defined: 9
//           ^ defined: 5
    counter = x
//  ^ defined: 7
//            ^ defined: 10
    return x + len(b)
//         ^ defined: 10
//             ^ defined:
//                 ^ defined: 9
}

func main() {
    r := helper(1, "s")
//       ^ defined: 9
    fmt.Println(r)
//  ^ defined: 3
//      ^ defined:
//              ^ defined: 23
    helper(r, "")
//  ^ defined: 9
//         ^ defined: 23
    undefined(r)
//  ^ defined:
}

const (
    Red = iota
    Green
)

var first, second = 1, 2

func palette() int {
    c := Red + Green
//       ^ defined: 37
//             ^ defined: 38
    return c + first + second
//         ^ defined: 44
//             ^ defined: 41
//                     ^ defined: 41
}
