typedef struct node {
  int value;
  struct node *next;
//       ^ defined: 1
} node_t;
enum color { RED, GREEN };
static node_t head;
//     ^ defined: 5
static enum color current = GREEN;
//          ^ defined: 6
//                          ^ defined: 6
int sum(node_t *list) {
  int total = 0;
  for (node_t *cursor = list; cursor != 0; cursor = cursor->next) {
//     ^ defined: 5
//                      ^ defined: 12
//                            ^ defined: 14
//                                         ^ defined: 14
//                                                  ^ defined: 14
//                                                          ^ defined: 3
    total += cursor->value;
//           ^ defined: 14
//                   ^ defined: 2
  }
  return total + RED;
//               ^ defined: 6
}
typedef int (*handler_t)(int code);
static handler_t registered;
//     ^ defined: 28
