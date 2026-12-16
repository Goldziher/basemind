-- A hiedb database of a two-module Haskell project plus the base package, in the table definitions
-- of HieDb.Create (wz1000/HieDb). Load with: sqlite3 project.hiedb ".read project.sql"
CREATE TABLE mods (hieFile TEXT NOT NULL PRIMARY KEY ON CONFLICT REPLACE, mod TEXT NOT NULL, unit TEXT NOT NULL, is_boot BOOL NOT NULL, hs_src TEXT UNIQUE ON CONFLICT REPLACE, is_real BOOL NOT NULL, hash TEXT NOT NULL UNIQUE ON CONFLICT REPLACE, CONSTRAINT modid UNIQUE (mod, unit, is_boot) ON CONFLICT REPLACE);
CREATE TABLE refs (hieFile TEXT NOT NULL, occ TEXT NOT NULL, mod TEXT NOT NULL, unit TEXT NOT NULL, sl INTEGER NOT NULL, sc INTEGER NOT NULL, el INTEGER NOT NULL, ec INTEGER NOT NULL, is_generated BOOLEAN NOT NULL);
CREATE TABLE defs (hieFile TEXT NOT NULL, occ TEXT NOT NULL, sl INTEGER NOT NULL, sc INTEGER NOT NULL, el INTEGER NOT NULL, ec INTEGER NOT NULL, PRIMARY KEY(hieFile, occ));
INSERT INTO mods VALUES
  ('.hie/Lib.hie', 'Lib', 'main', 0, 'src/Lib.hs', 1, 'h1'),
  ('.hie/Main.hie', 'Main', 'main', 0, 'app/Main.hs', 1, 'h2'),
  ('.hie/Base.hie', 'Base', 'base', 0, NULL, 0, 'h3');
INSERT INTO defs VALUES
  ('.hie/Lib.hie', 'v:greet', 5, 1, 5, 6),
  ('.hie/Lib.hie', 't:Config', 9, 6, 9, 12);
INSERT INTO refs VALUES
  ('.hie/Main.hie', 'v:greet', 'Lib', 'main', 7, 12, 7, 17, 0),
  ('.hie/Main.hie', 't:Config', 'Lib', 'main', 8, 20, 8, 26, 0),
  ('.hie/Main.hie', 'v:greet', 'Lib', 'main', 9, 3, 9, 8, 1),
  ('.hie/Main.hie', 'v:map', 'Base', 'base', 10, 3, 10, 6, 0);
