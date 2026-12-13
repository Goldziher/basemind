// Golden edges: a component tag binds to its import; the member of a member tag has no edge.
import Panel from './panel';
import { Button } from './button';
export const view = <Panel><Button label="x" /></Panel>;
//                   ^ defined: 2
//                          ^ defined: 3
export const header = <Panel.Header />;
//                     ^ defined: 2
//                           ^ defined:
