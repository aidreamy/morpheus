# Native integration with OpenCode and Kilo

## Phase 1 — Sessions and diagnostics

- [x] List server sessions in the correct workspace and load history by provider ID.
- [x] Open native sessions with their own identity and keep Morpheus sessions in their own history.
- [x] Show the selected history in the left panel of the TUI and GUI, with the agent name or logo.
- [x] Switch the history with Tab only when the sessions panel has focus.
- [x] Show list states and MCP, LSP, and formatter diagnostics. Confirm the selection with the TUI and GUI test builds and with the local server listing.
- [x] Review the phase with a subagent and fix the findings.

## Phase 2 — Interactive questions

- [x] Receive native questions during the turn and use the existing Morpheus dialog.
- [x] Send answers and rejections to the correct request, including when the turn is interrupted.
- [x] Validate the flow and review the phase with a subagent.

## Phase 3 — Per-message diff

- [x] Map a local message to the matching server message.
- [x] Fetch the native diff and show it in the message actions.
- [ ] Validate the flow and review the phase with a subagent.

## Phase 4 — Model variants and snapshots

- [x] Show the variants the model advertises and send the picked variant on the next turn.
- [x] Expose snapshot restore as an explicit server action, with confirmation for file changes.
- [ ] Validate the flows and review the phase with a subagent.

# Revisão da implementação de Issues

- [x] Mover o acesso a **Issues destination** para um bloco de configuração após o dashboard. Manter a área inicial das métricas e preservar a navegação por teclado e mouse.
- [x] Corrigir a mesclagem de `github.delegation` no `setup.json`. Salvar destino, harness, modo e fallback sem sobrescrever alterações concorrentes em outros campos. Cobrir o clique, o valor exibido e a reabertura.
- [x] Remover o toast do seletor de Issues. Exibir falhas de escrita no próprio diálogo.
- [x] Preservar a amostra pública em memória ao sair de Issues. Revalidar a coleta na entrada, deduplicar carregamentos e invalidar amostras de outro repositório. Invalidar o cache após trocar credenciais, inclusive ao salvar um token manual. Revalidar acesso antes de mostrar dados privados em uma nova visita.
- [x] Limitar retentativas a falhas transitórias de leitura, com backoff e jitter. Preservar a amostra pública após falhas e impedir o envio com uma amostra desatualizada.
- [x] Fechar detalhes baseados em índices quando a amostra é substituída, para que linhas e relatórios não mudem sob uma ação já iniciada.
- [x] Usar a resolução de harness configurada no envio para sessões novas, incluindo o fallback quando **Auto** estiver selecionado.
- [x] Restaurar Morpheus como opção padrão de **Issues harness** e permitir a delegação a um pane novo do Morpheus.
- [x] Usar o transporte selecionado em **Auto**, verificar a compatibilidade do destino uma vez por resolução e mostrar o harness efetivo na revisão. Permitir ACP ou Native no agente direto e confirmar o despacho, com o resultado no log.
- [x] Indicar opções exclusivas da GUI e combinações que exigem um harness externo antes de tentar enviar.
- [x] Cancelar pedidos interativos em background no modo Build e reservar Ask para destinos que verificam suporte ao modo.
- [x] Dar prioridade ao scroll do dashboard sobre a paginação das métricas enquanto o bloco de configuração estiver visível.
- [x] Criar logs de background com IDs definitivos, reservar os nomes sem sobrescrever arquivos e comunicar falhas antes de iniciar a sessão.

## Referências para atualização e retentativas

- Reutilizar a última amostra pública e atualizar na entrada quando ela expirar ou quando a coleta anterior falhar. [TanStack Query](https://tanstack.com/query/latest/docs/framework/react/guides/important-defaults)
- Repetir somente a leitura HTTP que falhou, com limite por leitura, orçamento compartilhado pela coleta, prazo e jitter. [AWS Builders’ Library](https://aws.amazon.com/builders-library/timeouts-retries-and-backoff-with-jitter/)
- Preservar o tratamento de limites de taxa e evitar polling periódico. [GitHub REST API](https://docs.github.com/en/rest/using-the-rest-api/best-practices-for-using-the-rest-api)
