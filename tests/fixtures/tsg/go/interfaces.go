package store

type Reader interface {
    Read(p []byte) (int, error)
}

type Closer interface {
    Close() error
}

type ReadCloser interface {
    Reader
//  ^ defined: 3
    Closer
//  ^ defined: 7
}

type File struct {
    ReadCloser
}

func use(rc ReadCloser, r Reader, f *File) {
//          ^ defined: 11
//                        ^ defined: 3
    rc.Read(nil)
//  ^ defined: 22
//     ^ defined: 4
    rc.Close()
//     ^ defined: 8
    r.Close()
//    ^ defined:
    f.Read(nil)
//  ^ defined: 22
//    ^ defined: 4
}
