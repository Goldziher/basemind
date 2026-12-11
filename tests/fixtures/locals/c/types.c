typedef struct node {
  int value;
  struct node *next;
//       ^ defined: 1
} node_t;
enum color { RED, GREEN };
static node_t head;
static enum color current = GREEN;
//          ^ defined: 6
//                          ^ defined: 6
int sum(node_t *list) {
//      ^ defined: 5
  int total = 0;
  for (node_t *cursor = list; cursor != 0; cursor = cursor->next) {
//     ^ defined: 5
//                      ^ defined: 11
//                            ^ defined: 14
//                                         ^ defined: 14
    total += cursor->value;
//  ^ defined: 13
//           ^ defined: 14
  }
  return total + RED;
//       ^ defined: 13
//               ^ defined: 6
}
typedef int (*handler_t)(int code);
static handler_t registered;
//     ^ defined: 27
