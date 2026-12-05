package main

import (
    alias "strings"
    . "math"
    _ "embed"
    "net/http"
    "sync"
    "github.com/acme/widget/v2"
    "gopkg.in/yaml.v3"
)

type Server struct {
    http.Handler
//  ^ defined: 7
    mu sync.Mutex
//     ^ defined: 8
}

func (s *Server) serve() {
    s.mu.Lock()
//  ^ defined: 20
//    ^ defined: 16
//       ^ defined:
    s.Handler.ServeHTTP(nil, nil)
//    ^ defined: 14
}

func run() {
    alias.ToUpper("x")
//  ^ defined: 4
//        ^ defined:
    http.Get("u")
//  ^ defined: 7
//       ^ defined:
    widget.New()
//  ^ defined: 9
    yaml.Marshal(1)
//  ^ defined: 10
    strings.ToLower("x")
//  ^ defined:
    Pi
//  ^ defined:
}
