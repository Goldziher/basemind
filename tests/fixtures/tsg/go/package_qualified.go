// --- path: a/a.go ---
// A package-qualified name binds to the exports of the files its import resolved to; the module path of
// the imports is example.com/m, and the two packages a and b both declare New.
package a

func New() int { return 1 }

type T struct{}

func (T) M() {}

func hidden() {}

// --- path: b/b.go ---
package b

func New() int { return 2 }

func Other() {}

// --- path: app/main.go ---
package main

import (
    "example.com/m/a"
    bb "example.com/m/b"
    . "example.com/m/c"
    "fmt"
)

func main() {
    a.New()
//  ^ defined: 25
//    ^ defined: 6
    bb.New()
//  ^ defined: 26
//     ^ defined: 17
    bb.Other()
//     ^ defined: 19
    a.hidden()
//    ^ defined:
    var t a.T
//          ^ defined: 8
//        ^ defined: 25
    fmt.Println(t)
//  ^ defined: 28
//      ^ defined:
    Dot()
//  ^ defined:
}
