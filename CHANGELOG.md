# Changelog

## Unreleased

### Fixed

- `achan drop scan` reads pending and other active items before terminal
  folders so a move to a rejected folder between reads does not make a
  staged file appear to be waiting again.
- `achan drop scan` and `achan drop import` ignore an unrelated regular file
  named `rejected` beside the inbox. They still refuse symbolic links there
  and regular files at configured terminal folder paths.
