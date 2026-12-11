struct inner { int deep; };
struct outer { struct inner in; int top; };
int nested(struct outer *o, struct outer arr[2]) {
  return o->in.deep + arr[1].top;
//       ^ defined: 3
//          ^ defined: 2
//             ^ defined: 1
//                    ^ defined: 3
//                           ^ defined: 2
}
typedef struct { int x; int y; } point_t;
int dist(point_t p, point_t *q) {
//       ^ defined: 11
//                  ^ defined: 11
  return p.x + q->y;
//       ^ defined: 12
//         ^ defined: 11
//             ^ defined: 12
//                ^ defined: 11
}
int unknown_member(struct outer v) {
  return v.missing;
//       ^ defined: 21
//         ^ defined:
}
