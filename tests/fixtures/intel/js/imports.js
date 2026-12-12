// Golden edges: every import form binds its local name; a member of a namespace has no edge.
import def from './mod';
import { named, other as alias } from './mod';
import * as ns from './ns';
import './side-effect';
const all = [def, named, alias, ns.member];
//           ^ defined: 2
//                ^ defined: 3
//                       ^ defined: 3
//                              ^ defined: 4
//                                 ^ defined:
