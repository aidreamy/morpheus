# Simplificação do harness

Cada fase tem um recorte próprio. A revisão em segundo plano começa após a
implementação da fase, em paralelo ao trabalho da próxima. Cada alteração
precisa preservar o comportamento observado pelos testes do recorte e pela
suíte do harness. Mudanças com diferenças sem cobertura ficam fora do diff.

## Preparar a linha de base

- [x] Alinhar o teste de parada na entrada do loop ao contrato atual e
  verificar que nenhum trabalho começa e o histórico anterior é preservado.
- [x] Registrar o resultado de `cargo test -p morpheus --lib harness::`.
  Após alinhar o teste, 518 aprovados, 0 falhas e 4 ignorados.

## Fase 1. Projeção do histórico

Compartilhar a regra de visibilidade e ordem reduz a chance de o histórico
enviado ao modelo divergir da exportação Markdown.

- [x] Caracterizar as duas saídas de um histórico restaurado com checkpoints,
  itens ocultos e resultado mascarado. Cobrir também um resultado órfão na
  abertura do histórico.
- [x] Reutilizar a projeção nos dois renderizadores, preservando a ordem das
  operações e o trabalho por item.
- [x] Rodar os testes de contexto e revisar a fase em segundo plano.

## Fase 2. Seleção de schemas locais

Uma seleção compartilhada reduz os pontos de manutenção quando uma ferramenta
muda de modo ou é omitida por configuração.

- [x] Cobrir os modos Ask, Build, Command, Manager e Yolo, omissões por nome
  e grupo, registro com LSP e conteúdo dos schemas.
- [x] Reutilizar a seleção de schemas locais no extrator, na lista efetiva e
  no diagnóstico de erros, preservando a ordem e a precedência de cada uso.
- [x] Verificar que o registro nativo e o prompt preservam seus contratos e
  revisar a fase em segundo plano.

## Fase 3. Decisões do loop e relatórios

Reduzir o estado local do loop torna as decisões de continuação mais fáceis
de acompanhar. Agrupar a formatação dos relatórios facilita revisar o texto
entregue por coworkers junto aos testes correspondentes.

- [x] Cobrir o reset da sequência de reescritas do plano após mudança do
  plano ou execução de outra ferramenta.
- [x] Encapsular a contagem e preservar os limites, o orçamento compartilhado
  e a ordem dos eventos emitidos pelo loop.
- [x] Compartilhar a formatação dos avisos de worktree e compactação com
  testes de saída literal, incluindo o tratamento de relatórios e erros.
- [x] Revisar a fase em segundo plano enquanto roda a validação final.

## Validação final

- [x] `cargo test -p morpheus --lib harness::` passou com 522 testes
  aprovados e 4 ignorados na execução padrão.
- [x] `cargo test -p morpheus --lib mcp::` passou com 66 testes
  aprovados e 2 ignorados na execução padrão.
- [x] `cargo check -p morpheus --lib` passou.
- [x] `cargo clippy -p morpheus --lib --tests --no-deps` passou sem avisos
  nas linhas alteradas. A execução com dependências encontrou erros em
  `morpheus-tools`, fora do diff.
- [x] `resumed_plan_rehydrates_tools_before_the_first_loop` passou em execução
  isolada. O teste continua marcado como ignorado na execução padrão por
  causa do travamento já documentado no teste.
