// --- path: svc/types.go ---
// The files of one directory with the same package clause share a scope; the section paths place the
// sections in directories, and the module path of the imports is example.com/m.
package svc

type Store struct{}

func (s Store) Get() int { return 1 }

const Limit = 10

var registry = map[string]int{}

func helper() int { return 1 }

// --- path: svc/run.go ---
package svc

func Run(s Store) int {
//             ^ defined: 6
    n := helper()
//       ^ defined: 14
    _ = Limit + len(registry)
//      ^ defined: 10
//              ^ defined:
//                         ^ defined: 12
    return n + Store.Get(s) + platform()
//             ^ defined: 6
//                   ^ defined: 8
//                                ^ defined: 42, 49
}

// --- path: svc/run_test.go ---
package svc

func check() int { return helper() }
//                         ^ defined: 14

// --- path: svc/platform_linux.go ---
package svc

func platform() int { return 1 }

// --- path: svc/platform_other.go ---
//go:build !linux

package svc

func platform() int { return 2 }

// --- path: svc/svc_test.go ---
package svc_test

import "example.com/m/svc"

func use() svc.Store {
//          ^ defined: 54
//              ^ defined: 6
    return helper()
//         ^ defined:
}

// --- path: other/other.go ---
package other

func helper() int { return 3 }

func Run() int { return Limit }
//                      ^ defined:
