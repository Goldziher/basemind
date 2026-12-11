// Golden edges: a literal global `require` is a file edge; a local `require` is some other function.
const fs = require('fs');
//         ^ defined:
const local = require('./local');
function shadow(require) { return require('./nope'); }
//                                ^ defined: 5
const lazy = () => import('./lazy');
const use = [fs, local, lazy];
//           ^ defined: 2
//               ^ defined: 4
//                      ^ defined: 7
