# Paridade da GUI com a TUI

Caixas marcadas indicam código implementado e compilado. As validações
funcionais e visuais pendentes aparecem separadamente.

## Revisão de cada entrega

1. Enviar o diff a um subagente para revisão independente.
2. Conferir cada achado no código, corrigir os defeitos confirmados e executar
   as verificações pertinentes.
3. Devolver o diff corrigido ao revisor. Repetir enquanto houver achados
   confirmados no escopo da entrega.
4. Registrar as validações ainda pendentes e commitar a entrega após uma
   rodada sem novos achados concretos e com os testes pertinentes aprovados.

## Aparência

- [x] Compartilhar o catálogo de temas e implementar `/themes` com persistência.
- [ ] Validar visualmente os temas e sua persistência entre reinicializações.
- [ ] Acrescentar busca e pré-visualização reversível ao seletor de temas.
- [ ] Avaliar os controles de aparência específicos do terminal (`/background`,
  `/wallpaper`, `/spinner` e `/bell`) para equivalentes úteis no desktop.

## Sessão e interação

- [x] Usar o modo escolhido no prompt e oferecer a opção adicional de aprovação.
- [ ] Validar os fluxos de permissões em modos restritivos e implementar o modo
  Command da TUI.
- [ ] Implementar filas de mensagens para a próxima requisição e o próximo ciclo,
  incluindo visualização e edição ou remoção.
- [x] Habilitar `ask_questions` com perguntas obrigatórias e opcionais,
  escolha única ou múltipla, respostas livres e cancelamento.
- [x] Executar os testes automatizados do formulário de perguntas.
- [x] Preservar rascunhos e respostas multilinha e oferecer navegação por teclado.
- [x] Indicar e revelar perguntas e permissões pendentes em abas e panes.
- [x] Cobrir no ACP a concorrência de pedidos, a parada, a sessão incorreta e
  a autenticação nas rotas persistente e por turno.
- [ ] Validar interativamente foco, IME, overlays e navegação em janelas estreitas.
- [x] Exibir raciocínio transmitido e restaurado do histórico, com controle
  de expansão e substituição ao reiniciar uma tentativa.
- [ ] Validar visualmente o raciocínio, inclusive durante streaming e retomada.
- [x] Mostrar ferramentas genéricas, seus argumentos, resultados e erros.
- [ ] Validar e complementar as caixas de ferramentas com visualizações adequadas
  para leitura, escrita, edição e diffs, busca, rede e demais ferramentas.
- [ ] Comparar streaming, erros e ações de mensagens com a TUI e preencher as lacunas.
- [ ] Comparar histórico, busca, seleção, anexos e edição do prompt com a TUI.
- [ ] Avaliar notificações, exportação, compactação, uso e tratamento de erros.

## Recursos e configurações

- [ ] Implementar reversão de sessão (`/undo`), instalação de modelos
  (`/download`) e controles de voz disponíveis na TUI.
- [ ] Avaliar suporte a RAG e às ferramentas `agents_call`, `agents_compact`,
  `agents_worktree` e `agents_task_*`, atualmente desativadas na GUI.
- [ ] Comparar comandos, provedores, modelos, ferramentas, roteamento e
  configurações com a TUI.
- [ ] Comparar explorador de arquivos, sessões, painéis laterais e atalhos.

## Exige planejamento de UX

- [ ] Definir com o usuário o desenho dos blocos de divisão de agent panes antes
  de alterar essa experiência.
