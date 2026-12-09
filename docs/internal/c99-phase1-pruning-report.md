# C++ Backend Pruning Mechanism — 10-Line Report

1. `reachable_symbols` computed by `main_analyzer.get_reachable_symbols()` (`main.rs:1131`) — tree-shaking from `main()` entry point.
2. `combined_fn_overloads` merges fn overloads from all modules + main analyzer (`main.rs:1115-1129`).
3. `prune_ast_for_reachability(ast, reachable, fn_overloads, is_main_file)` (`main.rs:555-577`) filters declarations by reachability.
4. **Main AST**: pruned with `is_main_file=true` for non-module projects (`main.rs:1751-1756`); module projects skip pruning (`main.rs:1748-1749`).
5. **Module ASTs**: NOT pruned at AST level (`main.rs:1623-1626`); only `@compile::` fns filtered (`main.rs:1631-1633`).
6. **Per-module**: each module gets own `CodeGenerator`, generates `.hpp`, accumulates type info (`main.rs:1638-1654`).
7. **Module projects** (`is_module_project`): main AST kept whole; linker `--gc-sections` handles dead code.
8. **Fn pruning**: `main` always kept; overloads use sig_key, single fns use name (`main.rs:586-609`).
9. **Type pruning**: Class/Struct/Enum/Blueprint/Machine/Object kept if `reachable.contains(name)` (`main.rs:612-807`).
10. **Method pruning**: main file filters methods by `Type::method` reachability; modules keep ALL methods of reachable types (`main.rs:631-633, 678-680, 773-775`).
